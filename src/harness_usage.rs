//! Local coding-agent harness usage & subscription tracker.
//!
//! Combines official documented local data sources and CLI commands:
//!
//! * **Antigravity (`agy`)**: live 5h / weekly quota buckets per model group
//!   via `agy usage --json` + recent session counts under
//!   `~/.gemini/antigravity-cli/brain`.
//! * **OpenCode (`opencode`)**: live OpenCode Go 5h / weekly / monthly
//!   subscription meters via `https://opencode.ai/inference/go/v1/usage`
//!   (authenticated with the user's active OpenCode credential passed only on
//!   `curl` stdin `-H @-`) + local token/model analytics from `opencode.db`
//!   (`session_message` v2 and `message` v1 via read-only `sqlite3`, falling
//!   back to `storage/message/**/*.json` or `opencode stats --json`).
//! * **Codex CLI**: `~/.codex/sessions/**/*.jsonl` live `rate_limits` and
//!   non-duplicated token deltas.
//! * **Claude Code**: `~/.claude/projects/**/*.jsonl` deduplicated by
//!   `message.id` (falling back to `stats-cache.json`).
//! * **Gemini CLI**: `~/.gemini/tmp/*/chats/session*.json`.
//! * **Other installed or configured harnesses**: detected via `PATH` and
//!   optional `[agents.subscriptions.<harness>]` entries in `config.toml`.
//!
//! All scanning runs on a one-shot background thread triggered on demand from
//! Agent Center (`Subscriptions` view).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::agents::{AgentKind, discover_installed_agents, resolve_executable};
use crate::config::{AgentsConfig, SubscriptionConfig, normalize_harness_key};

pub const WINDOW_5H_SECS: u64 = 5 * 3_600;
pub const WINDOW_7D_SECS: u64 = 7 * 86_400;
pub const WINDOW_30D_SECS: u64 = 30 * 86_400;

/// Skip files whose modification time is older than 30 days + 1 day slack.
const MTIME_SLACK_SECS: u64 = 86_400;
/// Cap individual JSONL log size to bound background CPU/memory.
const MAX_JSONL_BYTES: u64 = 64 * 1024 * 1024;
/// Cap individual whole-document JSON size (session JSON / stats cache).
const MAX_JSON_DOC_BYTES: u64 = 16 * 1024 * 1024;
/// Cap number of recent files scanned per harness.
const MAX_FILES_PER_HARNESS: usize = 2_000;
/// Cap max directory walk depth.
const MAX_WALK_DEPTH: usize = 5;
/// Timeout for CLI / HTTP usage probes so a slow command never stalls the UI.
const CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TokenTotals {
    /// Non-cached input tokens.
    pub input: u64,
    /// Assistant output tokens (excluding reasoning when split out).
    pub output: u64,
    /// Prompt cache read tokens.
    pub cache_read: u64,
    /// Prompt cache creation / write tokens.
    pub cache_write: u64,
    /// Extended thinking / reasoning tokens when reported separately.
    pub reasoning: u64,
    /// Number of assistant turns / API responses counted.
    pub messages: u64,
    /// API-equivalent estimated USD value (or exact cost when logged).
    pub estimated_cost_usd: f64,
}

impl TokenTotals {
    pub fn total_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
            .saturating_add(self.reasoning)
    }

    pub fn is_empty(&self) -> bool {
        self.total_tokens() == 0 && self.messages == 0 && self.estimated_cost_usd <= 0.0
    }

    /// Fraction of prompt tokens served from cache (`0.0..=1.0`).
    pub fn cache_hit_ratio(&self) -> Option<f32> {
        let prompt_total = self
            .input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write);
        if prompt_total == 0 || self.cache_read == 0 {
            return None;
        }
        Some((self.cache_read as f64 / prompt_total as f64).clamp(0.0, 1.0) as f32)
    }

    pub fn add_event(&mut self, event: &UsageEvent) {
        self.input = self.input.saturating_add(event.input);
        self.output = self.output.saturating_add(event.output);
        self.cache_read = self.cache_read.saturating_add(event.cache_read);
        self.cache_write = self.cache_write.saturating_add(event.cache_write);
        self.reasoning = self.reasoning.saturating_add(event.reasoning);
        self.messages = self.messages.saturating_add(1);
        self.estimated_cost_usd += event.cost_usd;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuotaWindow {
    /// Short label for the window (e.g. `"5h rolling"`, `"Gemini · 5h"`, `"7d weekly"`).
    pub label: String,
    /// Percentage used (`0.0..=100.0+`; values > 100 indicate budget exceeded).
    pub used_percent: f32,
    /// Unix timestamp (seconds) when the quota window resets, if known.
    pub resets_at_unix: Option<u64>,
    /// Human-readable metric summary (e.g. `"30% remaining"`, `"status: ok"`).
    pub detail: String,
    /// `true` if directly reported by the harness's live quota telemetry;
    /// `false` if computed locally against a `[agents.subscriptions.*]` target.
    pub live: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelUsage {
    pub model: String,
    pub tokens: u64,
    pub messages: u64,
    pub estimated_cost_usd: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageSource {
    /// Live quota percentages from CLI/API/rate-limit telemetry.
    LiveRateLimits,
    /// Local session/message database or logs.
    LocalLogs,
    /// Aggregate local stats cache fallback (e.g. Claude `stats-cache.json`).
    StatsCache,
    /// CLI installed or configured in `config.toml`, without local usage logs.
    InstalledOnly,
}

impl UsageSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::LiveRateLimits => "Live quota",
            Self::LocalLogs => "Local logs",
            Self::StatsCache => "Stats cache",
            Self::InstalledOnly => "Installed",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HarnessUsage {
    /// Canonical lowercase key (`"antigravity"`, `"opencode"`, `"claude"`, `"codex"`, ...).
    pub id: String,
    /// Human-friendly harness name (`"Antigravity"`, `"OpenCode"`, `"Claude Code"`, ...).
    pub name: String,
    /// Single-letter badge matching Agent Center conventions.
    pub badge: &'static str,
    /// Whether the harness binary was discovered in PATH / local data dir exists.
    pub installed: bool,
    /// How usage metrics were obtained.
    pub source: UsageSource,
    /// Subscription plan label (from config override or live harness telemetry).
    pub plan: Option<String>,
    /// Monthly subscription price configured by the user, if any.
    pub monthly_cost_usd: Option<f64>,
    /// Live or target-based quota windows (5h, weekly, monthly, per model group, etc.).
    pub quotas: Vec<QuotaWindow>,
    pub window_5h: TokenTotals,
    pub window_7d: TokenTotals,
    pub window_30d: TokenTotals,
    pub sessions_30d: u32,
    pub last_activity_unix: Option<u64>,
    pub top_models: Vec<ModelUsage>,
    pub data_path: Option<String>,
    pub note: Option<String>,
}

impl HarnessUsage {
    /// Highest known quota percentage across all reported windows.
    pub fn peak_quota_percent(&self) -> Option<f32> {
        self.quotas
            .iter()
            .map(|q| q.used_percent)
            .fold(None, |acc, v| Some(acc.map_or(v, |prev| prev.max(v))))
    }

    pub fn has_live_quota(&self) -> bool {
        self.quotas.iter().any(|q| q.live)
    }

    pub fn has_usage(&self) -> bool {
        !self.window_30d.is_empty() || !self.quotas.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HarnessUsageReport {
    pub generated_at_unix: u64,
    pub scan_duration_ms: u64,
    pub harnesses: Vec<HarnessUsage>,
}

impl HarnessUsageReport {
    pub fn total_5h_tokens(&self) -> u64 {
        self.harnesses.iter().fold(0u64, |acc, h| {
            acc.saturating_add(h.window_5h.total_tokens())
        })
    }

    pub fn total_7d_tokens(&self) -> u64 {
        self.harnesses.iter().fold(0u64, |acc, h| {
            acc.saturating_add(h.window_7d.total_tokens())
        })
    }

    pub fn total_30d_cost_usd(&self) -> f64 {
        self.harnesses
            .iter()
            .map(|h| h.window_30d.estimated_cost_usd)
            .sum()
    }

    pub fn total_monthly_sub_usd(&self) -> f64 {
        self.harnesses
            .iter()
            .filter_map(|h| h.monthly_cost_usd)
            .sum()
    }

    pub fn peak_quota(&self) -> Option<(&str, f32)> {
        self.harnesses
            .iter()
            .filter_map(|h| h.peak_quota_percent().map(|pct| (h.name.as_str(), pct)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }
}

#[derive(Clone, Debug)]
pub struct UsageEvent {
    pub timestamp: u64,
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    pub cost_usd: f64,
}

#[derive(Default)]
struct ScanAccumulator {
    window_5h: TokenTotals,
    window_7d: TokenTotals,
    window_30d: TokenTotals,
    models_30d: HashMap<String, (u64, u64, f64)>,
    sessions_30d: u32,
    last_activity_unix: Option<u64>,
    live_plan: Option<String>,
    live_quotas: Vec<QuotaWindow>,
    live_quota_ts: u64,
    source: Option<UsageSource>,
    data_path: Option<String>,
    note: Option<String>,
}

impl ScanAccumulator {
    fn record(&mut self, event: &UsageEvent, now_secs: u64) {
        if event.timestamp > now_secs.saturating_add(300) {
            return;
        }
        let age = now_secs.saturating_sub(event.timestamp);
        if age > WINDOW_30D_SECS {
            return;
        }
        self.window_30d.add_event(event);
        if age <= WINDOW_7D_SECS {
            self.window_7d.add_event(event);
        }
        if age <= WINDOW_5H_SECS {
            self.window_5h.add_event(event);
        }
        let total = event
            .input
            .saturating_add(event.output)
            .saturating_add(event.cache_read)
            .saturating_add(event.cache_write)
            .saturating_add(event.reasoning);
        let model_key = if event.model.is_empty() {
            "unknown".to_owned()
        } else {
            event.model.clone()
        };
        let entry = self.models_30d.entry(model_key).or_insert((0, 0, 0.0));
        entry.0 = entry.0.saturating_add(total);
        entry.1 = entry.1.saturating_add(1);
        entry.2 += event.cost_usd;

        self.last_activity_unix = Some(
            self.last_activity_unix
                .map_or(event.timestamp, |prev| prev.max(event.timestamp)),
        );
    }

    fn into_top_models(self) -> Vec<ModelUsage> {
        let mut models: Vec<ModelUsage> = self
            .models_30d
            .into_iter()
            .map(
                |(model, (tokens, messages, estimated_cost_usd))| ModelUsage {
                    model,
                    tokens,
                    messages,
                    estimated_cost_usd,
                },
            )
            .collect();
        models.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.model.cmp(&b.model)));
        models.truncate(5);
        models
    }
}

/// Collect a complete local + live usage and subscription report across all
/// detected and configured coding agent harnesses.
pub fn collect_usage_report(config: &AgentsConfig, now_secs: u64) -> HarnessUsageReport {
    let started = Instant::now();
    let installed_agents = discover_installed_agents(&config.presets);
    let mut installed_ids: HashSet<String> = HashSet::new();
    for agent in &installed_agents {
        if agent.installed {
            if let Some(cmd) = agent.kind.command_name() {
                installed_ids.insert(normalize_harness_key(cmd));
            }
            installed_ids.insert(normalize_harness_key(&agent.command));
        }
    }

    let claude_dirs = claude_data_dirs();
    let codex_dir = codex_data_dir();
    let opencode_dirs = opencode_data_dirs();
    let gemini_dir = gemini_data_dir();
    let agy_bin = resolve_executable("agy");
    let opencode_bin = resolve_executable("opencode");
    let agy_dir = antigravity_data_dir();

    // Run independent harness scanners concurrently so CLI/HTTP probes overlap
    // with local DB/log reads and finish in ~2-3 s instead of sequentially.
    let (agy_acc, opencode_acc, claude_acc, codex_acc, gemini_acc) = thread::scope(|scope| {
        let agy_handle =
            scope.spawn(|| scan_antigravity(agy_bin.as_deref(), agy_dir.as_deref(), now_secs));
        let opencode_handle =
            scope.spawn(|| scan_opencode(&opencode_dirs, opencode_bin.as_deref(), now_secs));
        let claude_handle = scope.spawn(|| scan_claude_dirs(&claude_dirs, now_secs));
        let codex_handle = scope.spawn(|| {
            codex_dir
                .as_deref()
                .map(|dir| scan_codex_dir(dir, now_secs))
                .unwrap_or_default()
        });
        let gemini_handle = scope.spawn(|| {
            gemini_dir
                .as_deref()
                .map(|dir| scan_gemini_dir(dir, now_secs))
                .unwrap_or_default()
        });

        (
            agy_handle.join().unwrap_or_default(),
            opencode_handle.join().unwrap_or_default(),
            claude_handle.join().unwrap_or_default(),
            codex_handle.join().unwrap_or_default(),
            gemini_handle.join().unwrap_or_default(),
        )
    });

    let mut harnesses = Vec::new();
    let mut handled_ids: HashSet<String> = HashSet::new();

    // 1. Antigravity
    if should_include(
        "antigravity",
        &agy_acc,
        &installed_ids,
        &config.subscriptions,
    ) {
        harnesses.push(build_harness(
            "antigravity",
            "Antigravity",
            "A",
            installed_ids.contains("antigravity") || agy_bin.is_some() || agy_dir.is_some(),
            agy_acc,
            config.subscriptions.get("antigravity"),
            Some("Live 5h & weekly quotas per model group via `agy usage --json`."),
        ));
        handled_ids.insert("antigravity".to_owned());
    }

    // 2. OpenCode
    if should_include(
        "opencode",
        &opencode_acc,
        &installed_ids,
        &config.subscriptions,
    ) {
        harnesses.push(build_harness(
            "opencode",
            "OpenCode",
            "O",
            installed_ids.contains("opencode")
                || opencode_bin.is_some()
                || !opencode_dirs.is_empty(),
            opencode_acc,
            config.subscriptions.get("opencode"),
            Some("Reads opencode.db token analytics + live OpenCode Go quota when authenticated."),
        ));
        handled_ids.insert("opencode".to_owned());
    }

    // 3. Claude Code
    if should_include("claude", &claude_acc, &installed_ids, &config.subscriptions) {
        harnesses.push(build_harness(
            "claude",
            "Claude Code",
            "C",
            installed_ids.contains("claude") || !claude_dirs.is_empty(),
            claude_acc,
            config.subscriptions.get("claude"),
            Some("Reads ~/.claude/projects JSONL (deduplicated by message ID). Configure [agents.subscriptions.claude] to track 5h/7d quota %."),
        ));
        handled_ids.insert("claude".to_owned());
    }

    // 4. Codex CLI
    if should_include("codex", &codex_acc, &installed_ids, &config.subscriptions) {
        harnesses.push(build_harness(
            "codex",
            "Codex",
            "X",
            installed_ids.contains("codex") || codex_dir.is_some(),
            codex_acc,
            config.subscriptions.get("codex"),
            Some("Reads ~/.codex/sessions JSONL including live 5h/7d rate-limit snapshots."),
        ));
        handled_ids.insert("codex".to_owned());
    }

    // 5. Gemini CLI
    if should_include("gemini", &gemini_acc, &installed_ids, &config.subscriptions) {
        harnesses.push(build_harness(
            "gemini",
            "Gemini CLI",
            "G",
            installed_ids.contains("gemini") || gemini_dir.is_some(),
            gemini_acc,
            config.subscriptions.get("gemini"),
            Some("Reads ~/.gemini/tmp/*/chats/session*.json local session logs."),
        ));
        handled_ids.insert("gemini".to_owned());
    }

    // 6. Other installed CLIs (Junie, Cursor, Aider, Goose, etc.)
    for agent in &installed_agents {
        if !agent.installed {
            continue;
        }
        let raw_key = agent.kind.command_name().unwrap_or(&agent.command);
        let id = normalize_harness_key(raw_key);
        if id.is_empty() || !handled_ids.insert(id.clone()) {
            continue;
        }
        let name = display_name_for_key(&id, Some(&agent.kind));
        let badge = badge_for_key(&id, Some(&agent.kind));
        harnesses.push(build_harness(
            &id,
            &name,
            badge,
            true,
            ScanAccumulator::default(),
            config.subscriptions.get(&id),
            Some("Add [agents.subscriptions.<name>] in config.toml to track this harness's subscription plan."),
        ));
    }

    // 7. Any user-configured subscriptions not yet in the list
    let mut extra_keys: Vec<&String> = config.subscriptions.keys().collect();
    extra_keys.sort();
    for key in extra_keys {
        let id = normalize_harness_key(key);
        if id.is_empty() || !handled_ids.insert(id.clone()) {
            continue;
        }
        let name = display_name_for_key(&id, None);
        let badge = badge_for_key(&id, None);
        harnesses.push(build_harness(
            &id,
            &name,
            badge,
            installed_ids.contains(&id),
            ScanAccumulator::default(),
            config.subscriptions.get(&id),
            Some("Configured via [agents.subscriptions] in config.toml."),
        ));
    }

    // Sort: active/with-usage first (live quota first, then peak quota desc,
    // then 7d/30d tokens desc), then configured plans, then alphabetical.
    harnesses.sort_by(|a, b| {
        b.has_usage()
            .cmp(&a.has_usage())
            .then_with(|| b.has_live_quota().cmp(&a.has_live_quota()))
            .then_with(|| {
                b.peak_quota_percent()
                    .unwrap_or(-1.0)
                    .total_cmp(&a.peak_quota_percent().unwrap_or(-1.0))
            })
            .then_with(|| b.window_7d.total_tokens().cmp(&a.window_7d.total_tokens()))
            .then_with(|| {
                b.window_30d
                    .total_tokens()
                    .cmp(&a.window_30d.total_tokens())
            })
            .then_with(|| b.plan.is_some().cmp(&a.plan.is_some()))
            .then_with(|| a.name.cmp(&b.name))
    });

    HarnessUsageReport {
        generated_at_unix: now_secs,
        scan_duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        harnesses,
    }
}

fn should_include(
    id: &str,
    acc: &ScanAccumulator,
    installed_ids: &HashSet<String>,
    subscriptions: &HashMap<String, SubscriptionConfig>,
) -> bool {
    !acc.window_30d.is_empty()
        || !acc.live_quotas.is_empty()
        || acc.data_path.is_some()
        || installed_ids.contains(id)
        || subscriptions.contains_key(id)
}

#[allow(clippy::too_many_arguments)]
fn build_harness(
    id: &str,
    name: &str,
    badge: &'static str,
    installed: bool,
    mut acc: ScanAccumulator,
    sub: Option<&SubscriptionConfig>,
    default_note: Option<&str>,
) -> HarnessUsage {
    let plan = sub
        .and_then(|s| s.plan.clone())
        .or_else(|| acc.live_plan.take());
    let monthly_cost_usd = sub.and_then(|s| s.monthly_cost_usd);

    let mut quotas = std::mem::take(&mut acc.live_quotas);
    let has_live = !quotas.is_empty();

    if !has_live {
        if let Some(limit) = sub.and_then(|s| s.window_5h_tokens)
            && limit > 0
        {
            let used = acc.window_5h.total_tokens();
            quotas.push(QuotaWindow {
                label: "5h window".to_owned(),
                used_percent: (used as f64 / limit as f64 * 100.0) as f32,
                resets_at_unix: None,
                detail: format!("{} / {} tok", format_tokens(used), format_tokens(limit)),
                live: false,
            });
        }

        if let Some(limit) = sub.and_then(|s| s.weekly_tokens)
            && limit > 0
        {
            let used = acc.window_7d.total_tokens();
            quotas.push(QuotaWindow {
                label: "7d weekly".to_owned(),
                used_percent: (used as f64 / limit as f64 * 100.0) as f32,
                resets_at_unix: None,
                detail: format!("{} / {} tok", format_tokens(used), format_tokens(limit)),
                live: false,
            });
        }
    }

    if let Some(budget) = sub.and_then(|s| s.monthly_budget_usd) {
        let spent = acc.window_30d.estimated_cost_usd;
        quotas.push(QuotaWindow {
            label: "30d budget".to_owned(),
            used_percent: (spent / budget * 100.0) as f32,
            resets_at_unix: None,
            detail: format!("${spent:.2} / ${budget:.2}"),
            live: false,
        });
    }

    let source = if has_live {
        UsageSource::LiveRateLimits
    } else if let Some(src) = acc.source {
        src
    } else if !acc.window_30d.is_empty() {
        UsageSource::LocalLogs
    } else {
        UsageSource::InstalledOnly
    };

    let window_5h = std::mem::take(&mut acc.window_5h);
    let window_7d = std::mem::take(&mut acc.window_7d);
    let window_30d = std::mem::take(&mut acc.window_30d);
    let sessions_30d = acc.sessions_30d;
    let last_activity_unix = acc.last_activity_unix;
    let data_path = acc.data_path.take();
    let note = acc.note.take().or_else(|| default_note.map(str::to_owned));
    let top_models = acc.into_top_models();

    HarnessUsage {
        id: id.to_owned(),
        name: name.to_owned(),
        badge,
        installed,
        source,
        plan,
        monthly_cost_usd,
        quotas,
        window_5h,
        window_7d,
        window_30d,
        sessions_30d,
        last_activity_unix,
        top_models,
        data_path,
        note,
    }
}

fn display_name_for_key(key: &str, kind: Option<&AgentKind>) -> String {
    match key {
        "claude" => "Claude Code".to_owned(),
        "codex" => "Codex".to_owned(),
        "opencode" => "OpenCode".to_owned(),
        "gemini" => "Gemini CLI".to_owned(),
        "antigravity" => "Antigravity".to_owned(),
        "junie" => "Junie".to_owned(),
        "cursor-agent" | "cursor" => "Cursor Agent".to_owned(),
        "aider" => "Aider".to_owned(),
        "goose" => "Goose".to_owned(),
        "qwen" => "Qwen Code".to_owned(),
        "crush" => "Crush".to_owned(),
        "amp" => "Amp".to_owned(),
        _ => kind
            .map(AgentKind::label)
            .unwrap_or_else(|| capitalize_first(key)),
    }
}

fn badge_for_key(key: &str, kind: Option<&AgentKind>) -> &'static str {
    match key {
        "claude" => "C",
        "codex" => "X",
        "opencode" => "O",
        "gemini" => "G",
        "antigravity" => "A",
        "junie" => "J",
        "cursor-agent" | "cursor" => "K",
        "aider" => "D",
        "qwen" => "Q",
        _ => kind.map(AgentKind::badge).unwrap_or("A"),
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Agent".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Timeout-bounded subprocess execution (never deadlocks stdout or leaks stdin)
// ---------------------------------------------------------------------------

fn run_command_with_timeout(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Option<String> {
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    let mut child = cmd.spawn().ok()?;
    if let Some(payload) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(payload);
        // Drop `stdin` so the child receives EOF right away.
    }

    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break None,
        }
    };

    let bytes = reader.join().ok()?;
    let status = status?;
    if !status.success() {
        return None;
    }
    String::from_utf8(bytes).ok()
}

// ---------------------------------------------------------------------------
// Data directory discovery
// ---------------------------------------------------------------------------

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

fn antigravity_data_dir() -> Option<PathBuf> {
    let p = home_dir()?.join(".gemini").join("antigravity-cli");
    p.is_dir().then_some(p)
}

fn claude_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(custom) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        let p = PathBuf::from(custom);
        if p.is_dir() {
            dirs.push(p);
        }
    }
    if let Some(home) = home_dir() {
        for rel in [".claude", ".config/claude"] {
            let p = home.join(rel);
            if p.is_dir() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    dirs
}

fn codex_data_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("CODEX_HOME") {
        let p = PathBuf::from(custom);
        if p.is_dir() {
            return Some(p);
        }
    }
    let p = home_dir()?.join(".codex");
    p.is_dir().then_some(p)
}

fn opencode_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        let p = PathBuf::from(xdg).join("opencode");
        if p.is_dir() {
            dirs.push(p);
        }
    }
    if let Some(home) = home_dir() {
        let local_share = home.join(".local").join("share").join("opencode");
        if local_share.is_dir() && !dirs.contains(&local_share) {
            dirs.push(local_share);
        }
        #[cfg(target_os = "macos")]
        {
            let mac = home
                .join("Library")
                .join("Application Support")
                .join("opencode");
            if mac.is_dir() && !dirs.contains(&mac) {
                dirs.push(mac);
            }
        }
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("opencode");
        if p.is_dir() && !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

fn gemini_data_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("GEMINI_CLI_HOME") {
        let p = PathBuf::from(custom).join(".gemini");
        if p.is_dir() {
            return Some(p);
        }
    }
    let p = home_dir()?.join(".gemini");
    p.is_dir().then_some(p)
}

fn abbreviate_home(path: &Path) -> String {
    if let Some(home) = home_dir()
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    path.display().to_string()
}

// ---------------------------------------------------------------------------
// 1. Antigravity scanner (`agy usage --json` + ~/.gemini/antigravity-cli/brain)
// ---------------------------------------------------------------------------

fn scan_antigravity(
    agy_bin: Option<&Path>,
    data_dir: Option<&Path>,
    now_secs: u64,
) -> ScanAccumulator {
    let mut acc = ScanAccumulator::default();

    // Count recent conversations (fast directory metadata scan only).
    if let Some(dir) = data_dir {
        let brain = dir.join("brain");
        if brain.is_dir()
            && let Ok(entries) = fs::read_dir(&brain)
        {
            let cutoff = now_secs.saturating_sub(WINDOW_30D_SECS);
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type()
                    && ft.is_dir()
                    && let Ok(meta) = entry.metadata()
                    && let Ok(mtime) = meta.modified()
                    && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
                {
                    let secs = dur.as_secs();
                    if secs >= cutoff {
                        acc.sessions_30d = acc.sessions_30d.saturating_add(1);
                        acc.last_activity_unix =
                            Some(acc.last_activity_unix.map_or(secs, |prev| prev.max(secs)));
                    }
                }
            }
        }
    }

    let Some(bin) = agy_bin else {
        return acc;
    };
    let mut cmd = crate::process::command(bin);
    cmd.args(["usage", "--json"]);
    if let Some(stdout) = run_command_with_timeout(cmd, None, CLI_PROBE_TIMEOUT)
        && parse_antigravity_usage_json(&stdout, now_secs, &mut acc)
    {
        acc.data_path = Some("agy usage --json".to_owned());
        acc.source = Some(UsageSource::LiveRateLimits);
    }
    acc
}

fn parse_antigravity_usage_json(raw: &str, now_secs: u64, acc: &mut ScanAccumulator) -> bool {
    let trimmed = raw.trim();
    // `agy usage --json` outputs a single JSON object (tolerating any leading log lines).
    let json_slice = trimmed
        .find('{')
        .map(|idx| &trimmed[idx..])
        .unwrap_or(trimmed);
    let Ok(root) = serde_json::from_str::<Value>(json_slice) else {
        return false;
    };
    let Some(groups) = root
        .pointer("/command/data/groups")
        .or_else(|| root.pointer("/data/groups"))
        .or_else(|| root.get("groups"))
        .and_then(Value::as_array)
    else {
        return false;
    };

    let mut quotas = Vec::new();
    for group in groups {
        let group_name = group
            .get("name")
            .and_then(Value::as_str)
            .map(shorten_agy_group)
            .unwrap_or_else(|| "Models".to_owned());
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };

        let mut group_windows: Vec<(u8, QuotaWindow)> = Vec::new();
        for bucket in buckets {
            let Some(remaining) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            if !remaining.is_finite() {
                continue;
            }
            let remaining_clamped = remaining.clamp(0.0, 1.0);
            let window_raw = bucket.get("window").and_then(Value::as_str).unwrap_or("");
            let window_lower = window_raw.to_ascii_lowercase();
            let (order, win_short) = match window_lower.as_str() {
                "5h" | "five_hour" | "rolling" => (0u8, "5h"),
                "weekly" | "7d" => (1u8, "7d"),
                "monthly" | "30d" => (2u8, "30d"),
                other if !other.is_empty() => (3u8, other),
                _ => (3u8, "quota"),
            };
            let resets_at = bucket
                .get("reset_time")
                .or_else(|| bucket.get("resets_at"))
                .and_then(parse_json_timestamp);
            let expired = resets_at.is_some_and(|ts| ts <= now_secs);
            let used_percent = if expired {
                0.0
            } else {
                ((1.0 - remaining_clamped) * 100.0) as f32
            };
            let rem_pct = (100.0 - used_percent).clamp(0.0, 100.0);
            let detail = if expired {
                "Window reset".to_owned()
            } else if rem_pct < 0.5 {
                "0% remaining · limit reached".to_owned()
            } else {
                format!("{rem_pct:.0}% remaining")
            };
            group_windows.push((
                order,
                QuotaWindow {
                    label: format!("{group_name} · {win_short}"),
                    used_percent,
                    resets_at_unix: (!expired).then_some(resets_at).flatten(),
                    detail,
                    live: true,
                },
            ));
        }
        group_windows.sort_by_key(|(order, _)| *order);
        quotas.extend(group_windows.into_iter().map(|(_, q)| q));
    }

    if quotas.is_empty() {
        return false;
    }
    acc.live_quotas = quotas;
    acc.live_plan = Some("Antigravity".to_owned());
    true
}

fn shorten_agy_group(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    if lower.starts_with("gemini") {
        "Gemini".to_owned()
    } else if lower.contains("claude") && lower.contains("gpt") {
        "Claude & GPT".to_owned()
    } else {
        name.trim()
            .trim_end_matches(" Models")
            .trim_end_matches(" models")
            .to_owned()
    }
}

// ---------------------------------------------------------------------------
// 2. OpenCode scanner (`opencode.db` v2/v1 + `storage/message` + live Go quota)
// ---------------------------------------------------------------------------

fn scan_opencode(dirs: &[PathBuf], opencode_bin: Option<&Path>, now_secs: u64) -> ScanAccumulator {
    let mut acc = ScanAccumulator::default();
    let mut sessions: HashSet<String> = HashSet::new();
    let mut saw_opencode_go = false;

    // 1. Primary local store: `opencode.db` (v2 `session_message`, then v1 `message`)
    for root in dirs {
        let db = root.join("opencode.db");
        if db.is_file()
            && scan_opencode_sqlite(&db, now_secs, &mut acc, &mut sessions, &mut saw_opencode_go)
        {
            acc.data_path = Some(abbreviate_home(&db));
            acc.sessions_30d = sessions.len() as u32;
            acc.source = Some(UsageSource::LocalLogs);
            break;
        }
    }

    // 2. Legacy file-per-message JSON store (`storage/message/**/*.json`)
    if acc.window_30d.is_empty() {
        let min_mtime = now_secs.saturating_sub(WINDOW_30D_SECS + MTIME_SLACK_SECS);
        for root in dirs {
            let msg_dir = root.join("storage").join("message");
            if msg_dir.is_dir() {
                if acc.data_path.is_none() {
                    acc.data_path = Some(abbreviate_home(&msg_dir));
                }
                let files = collect_recent_files(
                    &msg_dir,
                    "json",
                    min_mtime,
                    MAX_JSON_DOC_BYTES,
                    MAX_FILES_PER_HARNESS,
                );
                for file in files {
                    if let Ok(text) = fs::read_to_string(&file.path)
                        && let Ok(val) = serde_json::from_str::<Value>(&text)
                        && let Some((event, sid, is_go)) =
                            parse_opencode_message(&val, file.mtime_secs, false)
                    {
                        acc.record(&event, now_secs);
                        if let Some(sid) = sid {
                            sessions.insert(sid);
                        }
                        if is_go {
                            saw_opencode_go = true;
                        }
                    }
                }
            }
        }
        if !acc.window_30d.is_empty() {
            acc.sessions_30d = sessions.len() as u32;
            acc.source = Some(UsageSource::LocalLogs);
        }
    }

    // 3. Fallback CLI stats if `sqlite3` wasn't installed and JSON store was empty
    if acc.window_30d.is_empty()
        && let Some(bin) = opencode_bin
    {
        let mut cmd = crate::process::command(bin);
        cmd.args(["stats", "--json", "--days", "30", "--models", "--cost"]);
        if let Some(stdout) = run_command_with_timeout(cmd, None, CLI_PROBE_TIMEOUT)
            && parse_opencode_stats_json(&stdout, now_secs, &mut acc, &mut saw_opencode_go)
        {
            acc.data_path = Some("opencode stats --json".to_owned());
            acc.source = Some(UsageSource::LocalLogs);
        }
    }

    // 4. Live OpenCode Go subscription quota via official endpoint
    //    `https://opencode.ai/inference/go/v1/usage` (Bearer token passed only on curl stdin).
    if let Some((token, org_name)) = resolve_opencode_token(opencode_bin, dirs) {
        if let Some(live_quotas) = fetch_opencode_go_usage(&token, now_secs) {
            acc.live_quotas = live_quotas;
            acc.source = Some(UsageSource::LiveRateLimits);
            acc.live_plan = Some(match org_name {
                Some(org) if !org.is_empty() => format!("OpenCode Go · {org}"),
                _ => "OpenCode Go".to_owned(),
            });
            acc.note = Some(
                "Live 5h/weekly/monthly quota from OpenCode Go + local opencode.db analytics."
                    .to_owned(),
            );
        } else if saw_opencode_go {
            acc.live_plan = Some(match org_name {
                Some(org) if !org.is_empty() => format!("OpenCode Go · {org}"),
                _ => "OpenCode Go".to_owned(),
            });
        }
    } else if saw_opencode_go {
        acc.live_plan = Some("OpenCode Go".to_owned());
    }

    acc
}

fn scan_opencode_sqlite(
    db: &Path,
    now_secs: u64,
    acc: &mut ScanAccumulator,
    sessions: &mut HashSet<String>,
    saw_opencode_go: &mut bool,
) -> bool {
    let cutoff_ms = now_secs
        .saturating_sub(WINDOW_30D_SECS)
        .saturating_mul(1_000);

    // OpenCode v2 (`session_message`) first, then v1 (`message`).
    let queries = [
        format!(
            "SELECT session_id, time_created, \
             COALESCE(json_extract(data, '$.model.id'), json_extract(data, '$.modelID'), ''), \
             COALESCE(json_extract(data, '$.model.providerID'), json_extract(data, '$.providerID'), ''), \
             COALESCE(json_extract(data, '$.tokens.input'), 0), \
             COALESCE(json_extract(data, '$.tokens.output'), 0), \
             COALESCE(json_extract(data, '$.tokens.reasoning'), 0), \
             COALESCE(json_extract(data, '$.tokens.cache.read'), 0), \
             COALESCE(json_extract(data, '$.tokens.cache.write'), 0), \
             COALESCE(json_extract(data, '$.cost'), 0.0) \
             FROM session_message \
             WHERE type = 'assistant' AND time_created >= {cutoff_ms};"
        ),
        format!(
            "SELECT session_id, time_created, \
             COALESCE(json_extract(data, '$.modelID'), json_extract(data, '$.model.modelID'), json_extract(data, '$.model.id'), ''), \
             COALESCE(json_extract(data, '$.providerID'), json_extract(data, '$.model.providerID'), ''), \
             COALESCE(json_extract(data, '$.tokens.input'), 0), \
             COALESCE(json_extract(data, '$.tokens.output'), 0), \
             COALESCE(json_extract(data, '$.tokens.reasoning'), 0), \
             COALESCE(json_extract(data, '$.tokens.cache.read'), 0), \
             COALESCE(json_extract(data, '$.tokens.cache.write'), 0), \
             COALESCE(json_extract(data, '$.cost'), 0.0) \
             FROM message \
             WHERE json_extract(data, '$.role') = 'assistant' AND time_created >= {cutoff_ms};"
        ),
    ];

    for sql in queries {
        let mut cmd = crate::process::command("sqlite3");
        cmd.arg("-readonly")
            .arg("-separator")
            .arg("\t")
            .arg("-cmd")
            .arg(".timeout 1500")
            .arg(db)
            .arg(sql);
        let Some(stdout) = run_command_with_timeout(cmd, None, CLI_PROBE_TIMEOUT) else {
            continue;
        };
        let mut found = false;
        for line in stdout.lines() {
            if let Some((event, sid, is_go)) = parse_opencode_tsv_row(line) {
                acc.record(&event, now_secs);
                if !sid.is_empty() {
                    sessions.insert(sid);
                }
                if is_go {
                    *saw_opencode_go = true;
                }
                found = true;
            }
        }
        if found {
            return true;
        }
    }
    false
}

fn parse_opencode_tsv_row(line: &str) -> Option<(UsageEvent, String, bool)> {
    let mut cols = line.split('\t');
    let sid = cols.next()?.trim().to_owned();
    let raw_ts = cols.next()?.trim().parse::<u64>().ok()?;
    let ts = normalize_unix_ts(raw_ts);
    let model_raw = cols.next()?.trim();
    let provider = cols.next()?.trim();
    let input = cols.next()?.trim().parse::<u64>().unwrap_or(0);
    let output = cols.next()?.trim().parse::<u64>().unwrap_or(0);
    let reasoning = cols.next()?.trim().parse::<u64>().unwrap_or(0);
    let cache_read = cols.next()?.trim().parse::<u64>().unwrap_or(0);
    let cache_write = cols.next()?.trim().parse::<u64>().unwrap_or(0);
    let logged_cost = cols.next()?.trim().parse::<f64>().unwrap_or(0.0);

    if input == 0 && output == 0 && reasoning == 0 && cache_read == 0 && cache_write == 0 {
        return None;
    }
    let model = if model_raw.is_empty() {
        "opencode".to_owned()
    } else {
        model_raw.to_owned()
    };
    let cost_usd = if logged_cost.is_finite() && logged_cost > 0.0 {
        logged_cost
    } else {
        estimate_cost_usd(&model, input, output, cache_read, cache_write, reasoning)
    };
    let is_go = provider.eq_ignore_ascii_case("opencode-go");
    Some((
        UsageEvent {
            timestamp: ts,
            model,
            input,
            output,
            cache_read,
            cache_write,
            reasoning,
            cost_usd,
        },
        sid,
        is_go,
    ))
}

fn parse_opencode_message(
    val: &Value,
    fallback_ts: u64,
    assume_assistant: bool,
) -> Option<(UsageEvent, Option<String>, bool)> {
    if !assume_assistant && val.get("role").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let tokens = val.get("tokens")?;
    let input = json_u64(tokens, "input");
    let output = json_u64(tokens, "output");
    let reasoning = json_u64(tokens, "reasoning");
    let cache_read = tokens
        .pointer("/cache/read")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = tokens
        .pointer("/cache/write")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if input == 0 && output == 0 && reasoning == 0 && cache_read == 0 && cache_write == 0 {
        return None;
    }
    let ts = val
        .pointer("/time/completed")
        .or_else(|| val.pointer("/time/created"))
        .or_else(|| val.get("timestamp"))
        .and_then(parse_json_timestamp)
        .unwrap_or(fallback_ts);
    let model = val
        .pointer("/model/id")
        .or_else(|| val.get("modelID"))
        .or_else(|| val.pointer("/model/modelID"))
        .or_else(|| val.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("opencode")
        .to_owned();
    let provider = val
        .pointer("/model/providerID")
        .or_else(|| val.get("providerID"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let cost_usd = val
        .get("cost")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c > 0.0)
        .unwrap_or_else(|| {
            estimate_cost_usd(&model, input, output, cache_read, cache_write, reasoning)
        });
    let session_id = val
        .get("sessionID")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((
        UsageEvent {
            timestamp: ts,
            model,
            input,
            output,
            cache_read,
            cache_write,
            reasoning,
            cost_usd,
        },
        session_id,
        provider.eq_ignore_ascii_case("opencode-go"),
    ))
}

fn parse_opencode_stats_json(
    raw: &str,
    now_secs: u64,
    acc: &mut ScanAccumulator,
    saw_opencode_go: &mut bool,
) -> bool {
    let Ok(root) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let sessions = json_u64(&root, "sessions");
    let mut found = false;
    if let Some(models) = root.get("models").and_then(Value::as_array) {
        for entry in models {
            let Some(tokens) = entry.get("tokens") else {
                continue;
            };
            let input = json_u64(tokens, "input");
            let output = json_u64(tokens, "output");
            let reasoning = json_u64(tokens, "reasoning");
            let cache_read = tokens
                .pointer("/cache/read")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_write = tokens
                .pointer("/cache/write")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if input == 0 && output == 0 && reasoning == 0 && cache_read == 0 && cache_write == 0 {
                continue;
            }
            let model = entry
                .pointer("/model/id")
                .and_then(Value::as_str)
                .unwrap_or("opencode")
                .to_owned();
            if entry
                .pointer("/model/providerID")
                .and_then(Value::as_str)
                .is_some_and(|p| p.eq_ignore_ascii_case("opencode-go"))
            {
                *saw_opencode_go = true;
            }
            let steps = json_u64(entry, "steps").max(1);
            let logged_cost = entry.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
            let cost_usd = if logged_cost.is_finite() && logged_cost > 0.0 {
                logged_cost
            } else {
                estimate_cost_usd(&model, input, output, cache_read, cache_write, reasoning)
            };
            let total_tokens = input
                .saturating_add(output)
                .saturating_add(reasoning)
                .saturating_add(cache_read)
                .saturating_add(cache_write);
            acc.window_30d.input = acc.window_30d.input.saturating_add(input);
            acc.window_30d.output = acc.window_30d.output.saturating_add(output);
            acc.window_30d.reasoning = acc.window_30d.reasoning.saturating_add(reasoning);
            acc.window_30d.cache_read = acc.window_30d.cache_read.saturating_add(cache_read);
            acc.window_30d.cache_write = acc.window_30d.cache_write.saturating_add(cache_write);
            acc.window_30d.messages = acc.window_30d.messages.saturating_add(steps);
            acc.window_30d.estimated_cost_usd += cost_usd;
            let slot = acc.models_30d.entry(model).or_insert((0, 0, 0.0));
            slot.0 = slot.0.saturating_add(total_tokens);
            slot.1 = slot.1.saturating_add(steps);
            slot.2 += cost_usd;
            found = true;
        }
    }
    if found {
        acc.sessions_30d = sessions.min(u64::from(u32::MAX)) as u32;
        acc.last_activity_unix = Some(now_secs);
    }
    found
}

/// Resolve the user's active OpenCode credential (in-memory only, never logged).
fn resolve_opencode_token(
    opencode_bin: Option<&Path>,
    dirs: &[PathBuf],
) -> Option<(String, Option<String>)> {
    // 1. Official `opencode auth export` (reads active v2 OAuth/account credential)
    if let Some(bin) = opencode_bin {
        let mut cmd = crate::process::command(bin);
        cmd.args(["auth", "export"]);
        if let Some(stdout) = run_command_with_timeout(cmd, None, Duration::from_secs(4))
            && let Some(found) = parse_opencode_auth_export(&stdout)
        {
            return Some(found);
        }
    }

    // 2. Environment variables
    for var in ["OPENCODE_API_KEY", "OPENCODE_ZEN_API_KEY"] {
        if let Ok(tok) = std::env::var(var) {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_owned(), None));
            }
        }
    }

    // 3. Fallback local credential files (`account.json` / `auth.json`)
    for root in dirs {
        let account = root.join("account.json");
        if let Ok(text) = fs::read_to_string(&account)
            && let Ok(val) = serde_json::from_str::<Value>(&text)
            && let Some(accounts) = val.get("accounts").and_then(Value::as_object)
        {
            for entry in accounts.values() {
                let sid = entry.get("serviceID").and_then(Value::as_str).unwrap_or("");
                if sid == "opencode" || sid == "opencode-go" {
                    let tok = entry
                        .pointer("/credential/access")
                        .or_else(|| entry.pointer("/credential/key"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(tok) = tok {
                        return Some((tok.to_owned(), None));
                    }
                }
            }
        }
        let auth = root.join("auth.json");
        if let Ok(text) = fs::read_to_string(&auth)
            && let Ok(val) = serde_json::from_str::<Value>(&text)
        {
            for key in ["opencode", "opencode-go"] {
                let tok = val
                    .get(key)
                    .and_then(|v| {
                        v.get("access")
                            .or_else(|| v.get("key"))
                            .and_then(Value::as_str)
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(tok) = tok {
                    return Some((tok.to_owned(), None));
                }
            }
        }
    }
    None
}

fn parse_opencode_auth_export(raw: &str) -> Option<(String, Option<String>)> {
    let val = serde_json::from_str::<Value>(raw).ok()?;
    let items = val.as_array()?;
    let mut fallback: Option<(String, Option<String>)> = None;

    for item in items {
        let integration = item
            .get("integrationID")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !integration.eq_ignore_ascii_case("opencode")
            && !integration.eq_ignore_ascii_case("opencode-go")
        {
            continue;
        }
        let active = item.get("active").and_then(Value::as_bool).unwrap_or(false);
        let Some(value) = item.get("value").filter(|v| v.is_object()) else {
            continue;
        };
        let tok = value
            .get("access")
            .or_else(|| value.get("key"))
            .or_else(|| value.get("token"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let org = value
            .pointer("/metadata/orgName")
            .or_else(|| item.get("label"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if active {
            return Some((tok.to_owned(), org));
        }
        if fallback.is_none() {
            fallback = Some((tok.to_owned(), org));
        }
    }
    fallback
}

/// Fetch live OpenCode Go subscription quota via `curl`, passing the Bearer
/// header exclusively on stdin (`-H @-`) so the token never appears in argv.
fn fetch_opencode_go_usage(token: &str, now_secs: u64) -> Option<Vec<QuotaWindow>> {
    // Reject CR/LF in token so the header block cannot be injected.
    if token.contains('\r') || token.contains('\n') {
        return None;
    }
    let headers = format!("Authorization: Bearer {token}\nAccept: application/json\n");
    let mut cmd = crate::process::command("curl");
    cmd.args([
        "-sS",
        "--fail",
        "--max-time",
        "6",
        "-H",
        "@-",
        "https://opencode.ai/inference/go/v1/usage",
    ]);
    let body = run_command_with_timeout(cmd, Some(headers.as_bytes()), HTTP_PROBE_TIMEOUT)?;
    parse_opencode_go_usage_json(&body, now_secs)
}

fn parse_opencode_go_usage_json(raw: &str, now_secs: u64) -> Option<Vec<QuotaWindow>> {
    let root = serde_json::from_str::<Value>(raw).ok()?;
    let usage = root.get("usage").unwrap_or(&root);
    let mut quotas = Vec::new();

    for (keys, label) in [
        (&["rolling", "rollingUsage"][..], "5h rolling"),
        (&["weekly", "weeklyUsage"][..], "7d weekly"),
        (&["monthly", "monthlyUsage"][..], "30d monthly"),
    ] {
        let Some(obj) = keys
            .iter()
            .find_map(|k| usage.get(*k).filter(|v| v.is_object()))
        else {
            continue;
        };
        let raw_pct = obj
            .get("percent")
            .or_else(|| obj.get("usagePercent"))
            .and_then(Value::as_f64);
        let Some(raw_pct) = raw_pct.filter(|v| v.is_finite()) else {
            continue;
        };
        let resets_at = obj
            .get("resetsAt")
            .or_else(|| obj.get("resets_at"))
            .and_then(parse_json_timestamp)
            .or_else(|| {
                obj.get("resetInSec")
                    .and_then(Value::as_u64)
                    .map(|sec| now_secs.saturating_add(sec))
            });
        let expired = resets_at.is_some_and(|ts| ts <= now_secs);
        let used_percent = if expired {
            0.0
        } else {
            raw_pct.clamp(0.0, 100.0) as f32
        };

        let status = obj.get("status").and_then(Value::as_str);
        let dollars_detail = match (
            obj.get("usageDollars").and_then(Value::as_f64),
            obj.get("limitDollars").and_then(Value::as_f64),
        ) {
            (Some(u), Some(l)) if u.is_finite() && l.is_finite() && l > 0.0 => {
                Some(format!("${u:.2} / ${l:.2}"))
            }
            _ => None,
        };
        let detail = if expired {
            "Window reset".to_owned()
        } else if let Some(d) = dollars_detail {
            d
        } else if let Some(st) = status {
            format!(
                "Status: {st} · {:.0}% remaining",
                (100.0 - used_percent).max(0.0)
            )
        } else {
            format!("{:.0}% remaining", (100.0 - used_percent).max(0.0))
        };

        quotas.push(QuotaWindow {
            label: label.to_owned(),
            used_percent,
            resets_at_unix: (!expired).then_some(resets_at).flatten(),
            detail,
            live: true,
        });
    }

    (!quotas.is_empty()).then_some(quotas)
}

// ---------------------------------------------------------------------------
// Bounded recent-file collector
// ---------------------------------------------------------------------------

struct CandidateFile {
    path: PathBuf,
    mtime_secs: u64,
}

fn collect_recent_files(
    root: &Path,
    ext: &str,
    min_mtime_secs: u64,
    max_bytes: u64,
    max_files: usize,
) -> Vec<CandidateFile> {
    let mut found = Vec::new();
    walk_recent(root, ext, min_mtime_secs, max_bytes, 0, &mut found);
    found.sort_by_key(|a| std::cmp::Reverse(a.mtime_secs));
    found.truncate(max_files);
    found
}

fn walk_recent(
    dir: &Path,
    ext: &str,
    min_mtime_secs: u64,
    max_bytes: u64,
    depth: usize,
    out: &mut Vec<CandidateFile>,
) {
    if depth > MAX_WALK_DEPTH || out.len() >= MAX_FILES_PER_HARNESS * 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            walk_recent(&path, ext, min_mtime_secs, max_bytes, depth + 1, out);
        } else if file_type.is_file() {
            let matches_ext = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext));
            if !matches_ext {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() == 0 || meta.len() > max_bytes {
                continue;
            }
            let mtime_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if mtime_secs < min_mtime_secs {
                continue;
            }
            out.push(CandidateFile { path, mtime_secs });
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Claude Code scanner (~/.claude/projects/**/*.jsonl + stats-cache.json)
// ---------------------------------------------------------------------------

fn scan_claude_dirs(dirs: &[PathBuf], now_secs: u64) -> ScanAccumulator {
    let mut acc = ScanAccumulator::default();
    let min_mtime = now_secs.saturating_sub(WINDOW_30D_SECS + MTIME_SLACK_SECS);
    let mut line_buf = String::with_capacity(4096);

    for root in dirs {
        let projects = root.join("projects");
        if projects.is_dir() {
            if acc.data_path.is_none() {
                acc.data_path = Some(abbreviate_home(&projects));
            }
            let files = collect_recent_files(
                &projects,
                "jsonl",
                min_mtime,
                MAX_JSONL_BYTES,
                MAX_FILES_PER_HARNESS,
            );
            for file in files {
                if scan_claude_jsonl(
                    &file.path,
                    file.mtime_secs,
                    now_secs,
                    &mut line_buf,
                    &mut acc,
                ) {
                    acc.sessions_30d = acc.sessions_30d.saturating_add(1);
                }
            }
        }
    }

    if !acc.window_30d.is_empty() {
        acc.source = Some(UsageSource::LocalLogs);
        return acc;
    }

    for root in dirs {
        let stats = root.join("stats-cache.json");
        if stats.is_file() && parse_claude_stats_cache(&stats, now_secs, &mut acc) {
            acc.data_path = Some(abbreviate_home(&stats));
            acc.source = Some(UsageSource::StatsCache);
            break;
        }
    }
    acc
}

fn scan_claude_jsonl(
    path: &Path,
    fallback_ts: u64,
    now_secs: u64,
    line_buf: &mut String,
    acc: &mut ScanAccumulator,
) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut reader = BufReader::with_capacity(32 * 1024, file);
    let mut deduped: HashMap<String, UsageEvent> = HashMap::new();
    let mut anon_events: Vec<UsageEvent> = Vec::new();
    let cutoff = now_secs.saturating_sub(WINDOW_30D_SECS);

    loop {
        line_buf.clear();
        let Ok(read) = reader.read_line(line_buf) else {
            break;
        };
        if read == 0 {
            break;
        }
        if !line_buf.contains("\"usage\"") {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line_buf) else {
            continue;
        };
        let is_assistant = row.get("type").and_then(Value::as_str) == Some("assistant")
            || row
                .pointer("/message/role")
                .and_then(Value::as_str)
                .is_some_and(|r| r == "assistant");
        if !is_assistant {
            continue;
        }
        let Some(usage) = row.pointer("/message/usage").or_else(|| row.get("usage")) else {
            continue;
        };
        let input = json_u64(usage, "input_tokens");
        let output = json_u64(usage, "output_tokens");
        let cache_read = json_u64(usage, "cache_read_input_tokens");
        let cache_write = json_u64(usage, "cache_creation_input_tokens");
        if input == 0 && output == 0 && cache_read == 0 && cache_write == 0 {
            continue;
        }
        let ts = row
            .get("timestamp")
            .and_then(parse_json_timestamp)
            .unwrap_or(fallback_ts);
        if ts < cutoff {
            continue;
        }
        let model = row
            .pointer("/message/model")
            .or_else(|| row.get("model"))
            .and_then(Value::as_str)
            .unwrap_or("claude")
            .to_owned();
        let cost_usd = row
            .get("costUSD")
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c > 0.0)
            .unwrap_or_else(|| {
                estimate_cost_usd(&model, input, output, cache_read, cache_write, 0)
            });

        let event = UsageEvent {
            timestamp: ts,
            model,
            input,
            output,
            cache_read,
            cache_write,
            reasoning: 0,
            cost_usd,
        };

        let msg_id = row
            .pointer("/message/id")
            .or_else(|| row.get("requestId"))
            .and_then(Value::as_str);
        if let Some(id) = msg_id
            && !id.is_empty()
        {
            match deduped.get_mut(id) {
                Some(existing) => {
                    if event.output >= existing.output {
                        *existing = event;
                    }
                }
                None => {
                    deduped.insert(id.to_owned(), event);
                }
            }
        } else {
            anon_events.push(event);
        }
    }

    let had_events = !deduped.is_empty() || !anon_events.is_empty();
    for event in deduped.values() {
        acc.record(event, now_secs);
    }
    for event in &anon_events {
        acc.record(event, now_secs);
    }
    had_events
}

fn parse_claude_stats_cache(path: &Path, now_secs: u64, acc: &mut ScanAccumulator) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() == 0 || meta.len() > MAX_JSON_DOC_BYTES {
        return false;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let Some(models) = root.get("modelUsage").and_then(Value::as_object) else {
        return false;
    };
    let ts = root
        .get("lastComputedDate")
        .and_then(parse_json_timestamp)
        .unwrap_or(now_secs);
    let mut found = false;
    for (model, stats) in models {
        let input = json_u64(stats, "inputTokens");
        let output = json_u64(stats, "outputTokens");
        let cache_read = json_u64(stats, "cacheReadInputTokens");
        let cache_write = json_u64(stats, "cacheCreationInputTokens");
        if input == 0 && output == 0 && cache_read == 0 && cache_write == 0 {
            continue;
        }
        let cost_usd = stats
            .get("costUSD")
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c > 0.0)
            .unwrap_or_else(|| estimate_cost_usd(model, input, output, cache_read, cache_write, 0));
        let event = UsageEvent {
            timestamp: ts,
            model: model.clone(),
            input,
            output,
            cache_read,
            cache_write,
            reasoning: 0,
            cost_usd,
        };
        acc.record(&event, now_secs);
        found = true;
    }
    found
}

// ---------------------------------------------------------------------------
// 4. Codex CLI scanner (~/.codex/sessions/**/*.jsonl)
// ---------------------------------------------------------------------------

fn scan_codex_dir(root: &Path, now_secs: u64) -> ScanAccumulator {
    let mut acc = ScanAccumulator::default();
    let min_mtime = now_secs.saturating_sub(WINDOW_30D_SECS + MTIME_SLACK_SECS);
    let mut line_buf = String::with_capacity(4096);
    let mut all_files = Vec::new();

    for sub in ["sessions", "archived_sessions"] {
        let dir = root.join(sub);
        if dir.is_dir() {
            if acc.data_path.is_none() {
                acc.data_path = Some(abbreviate_home(&dir));
            }
            all_files.extend(collect_recent_files(
                &dir,
                "jsonl",
                min_mtime,
                MAX_JSONL_BYTES,
                MAX_FILES_PER_HARNESS,
            ));
        }
    }
    all_files.sort_by_key(|a| std::cmp::Reverse(a.mtime_secs));
    all_files.truncate(MAX_FILES_PER_HARNESS);

    for file in all_files {
        if scan_codex_jsonl(
            &file.path,
            file.mtime_secs,
            now_secs,
            &mut line_buf,
            &mut acc,
        ) {
            acc.sessions_30d = acc.sessions_30d.saturating_add(1);
        }
    }
    if !acc.window_30d.is_empty() && acc.source.is_none() {
        acc.source = Some(UsageSource::LocalLogs);
    }
    acc
}

fn scan_codex_jsonl(
    path: &Path,
    fallback_ts: u64,
    now_secs: u64,
    line_buf: &mut String,
    acc: &mut ScanAccumulator,
) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut reader = BufReader::with_capacity(32 * 1024, file);
    let mut current_model = String::from("codex");
    let mut prev_total: Option<(u64, u64, u64, u64)> = None;
    let mut had_events = false;

    loop {
        line_buf.clear();
        let Ok(read) = reader.read_line(line_buf) else {
            break;
        };
        if read == 0 {
            break;
        }
        let has_token_count = line_buf.contains("\"token_count\"");
        let has_context =
            line_buf.contains("\"turn_context\"") || line_buf.contains("\"session_meta\"");
        if !has_token_count && !has_context {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line_buf) else {
            continue;
        };
        let row_type = row.get("type").and_then(Value::as_str).unwrap_or("");
        if row_type == "turn_context" || row_type == "session_meta" {
            if let Some(model) = row
                .pointer("/payload/model")
                .or_else(|| row.pointer("/payload/model_name"))
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
            {
                current_model.clear();
                current_model.push_str(model);
            }
            continue;
        }
        if row_type != "event_msg" {
            continue;
        }
        let Some(payload) = row.get("payload") else {
            continue;
        };
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let ts = row
            .get("timestamp")
            .and_then(parse_json_timestamp)
            .unwrap_or(fallback_ts);

        if let Some(rl) = payload.get("rate_limits").filter(|v| v.is_object()) {
            let plan = rl
                .get("plan_type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(format_codex_plan);
            let mut windows = Vec::new();
            if let Some(w) = rl
                .get("primary")
                .and_then(|w| parse_codex_quota_window(w, "5h session", now_secs))
            {
                windows.push(w);
            }
            if let Some(w) = rl
                .get("secondary")
                .and_then(|w| parse_codex_quota_window(w, "7d weekly", now_secs))
            {
                windows.push(w);
            }
            if (!windows.is_empty() || plan.is_some()) && ts >= acc.live_quota_ts {
                acc.live_quota_ts = ts;
                if plan.is_some() {
                    acc.live_plan = plan;
                }
                if !windows.is_empty() {
                    acc.live_quotas = windows;
                }
            }
        }

        let Some(info) = payload.get("info").filter(|v| v.is_object()) else {
            continue;
        };
        if let Some(model) = info
            .get("model")
            .or_else(|| info.get("model_name"))
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        {
            current_model.clear();
            current_model.push_str(model);
        }

        let delta = if let Some(total) = info.get("total_token_usage").filter(|v| v.is_object()) {
            let cur = extract_codex_usage_tuple(total);
            if prev_total == Some(cur) {
                continue;
            }
            let d = match prev_total {
                Some(prev) => (
                    cur.0.saturating_sub(prev.0),
                    cur.1.saturating_sub(prev.1),
                    cur.2.saturating_sub(prev.2),
                    cur.3.saturating_sub(prev.3),
                ),
                None => info
                    .get("last_token_usage")
                    .filter(|v| v.is_object())
                    .map(extract_codex_usage_tuple)
                    .unwrap_or(cur),
            };
            prev_total = Some(cur);
            d
        } else if let Some(last) = info.get("last_token_usage").filter(|v| v.is_object()) {
            extract_codex_usage_tuple(last)
        } else {
            continue;
        };

        let (raw_input, cached_input, raw_output, reasoning) = delta;
        if raw_input == 0 && cached_input == 0 && raw_output == 0 && reasoning == 0 {
            continue;
        }
        let uncached_input = raw_input.saturating_sub(cached_input);
        let visible_output = raw_output.saturating_sub(reasoning);
        let cost_usd = estimate_cost_usd(
            &current_model,
            uncached_input,
            visible_output,
            cached_input,
            0,
            reasoning,
        );
        let event = UsageEvent {
            timestamp: ts,
            model: current_model.clone(),
            input: uncached_input,
            output: visible_output,
            cache_read: cached_input,
            cache_write: 0,
            reasoning,
            cost_usd,
        };
        acc.record(&event, now_secs);
        had_events = true;
    }

    had_events
}

fn extract_codex_usage_tuple(obj: &Value) -> (u64, u64, u64, u64) {
    let input = json_u64(obj, "input_tokens");
    let cached = json_u64(obj, "cached_input_tokens");
    let output = json_u64(obj, "output_tokens");
    let reasoning = json_u64(obj, "reasoning_output_tokens");
    (input, cached, output, reasoning)
}

fn parse_codex_quota_window(
    window: &Value,
    default_label: &str,
    now_secs: u64,
) -> Option<QuotaWindow> {
    let raw_pct = window.get("used_percent").and_then(Value::as_f64)?;
    if !raw_pct.is_finite() {
        return None;
    }
    let resets_at = window.get("resets_at").and_then(parse_json_timestamp);
    let label = window
        .get("window_minutes")
        .and_then(Value::as_u64)
        .map(format_window_minutes)
        .unwrap_or_else(|| default_label.to_owned());

    let expired = resets_at.is_some_and(|r| r <= now_secs);
    let used_percent = if expired {
        0.0
    } else {
        raw_pct.clamp(0.0, 100.0) as f32
    };
    let detail = if expired {
        "Window reset · awaiting next turn".to_owned()
    } else {
        format!(
            "{:.0}% remaining · live rate limit",
            (100.0 - used_percent).max(0.0)
        )
    };
    Some(QuotaWindow {
        label,
        used_percent,
        resets_at_unix: (!expired).then_some(resets_at).flatten(),
        detail,
        live: true,
    })
}

fn format_window_minutes(minutes: u64) -> String {
    if minutes == 0 {
        return "Session".to_owned();
    }
    if minutes.is_multiple_of(1_440) {
        let days = minutes / 1_440;
        if days == 7 {
            "7d weekly".to_owned()
        } else {
            format!("{days}d window")
        }
    } else if minutes.is_multiple_of(60) {
        format!("{}h session", minutes / 60)
    } else {
        format!("{minutes}m window")
    }
}

fn format_codex_plan(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "plus" => "ChatGPT Plus".to_owned(),
        "pro" => "ChatGPT Pro".to_owned(),
        "team" => "ChatGPT Team".to_owned(),
        "enterprise" => "ChatGPT Enterprise".to_owned(),
        "free" => "Free".to_owned(),
        other => capitalize_first(other),
    }
}

// ---------------------------------------------------------------------------
// 5. Gemini CLI scanner (~/.gemini/tmp/*/chats/session*.json)
// ---------------------------------------------------------------------------

fn scan_gemini_dir(root: &Path, now_secs: u64) -> ScanAccumulator {
    let mut acc = ScanAccumulator::default();
    let min_mtime = now_secs.saturating_sub(WINDOW_30D_SECS + MTIME_SLACK_SECS);
    let tmp_dir = root.join("tmp");
    if !tmp_dir.is_dir() {
        return acc;
    }
    acc.data_path = Some(abbreviate_home(&tmp_dir));

    let files = collect_recent_files(
        &tmp_dir,
        "json",
        min_mtime,
        MAX_JSON_DOC_BYTES,
        MAX_FILES_PER_HARNESS,
    );
    for file in files {
        let name = file.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.starts_with("session") {
            continue;
        }
        if scan_gemini_session(&file.path, file.mtime_secs, now_secs, &mut acc) {
            acc.sessions_30d = acc.sessions_30d.saturating_add(1);
        }
    }
    if !acc.window_30d.is_empty() {
        acc.source = Some(UsageSource::LocalLogs);
    }
    acc
}

fn scan_gemini_session(
    path: &Path,
    fallback_ts: u64,
    now_secs: u64,
    acc: &mut ScanAccumulator,
) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    if !text.contains("\"tokens\"") {
        return false;
    }
    let Ok(root) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let Some(messages) = root.get("messages").and_then(Value::as_array) else {
        return false;
    };
    let session_ts = root
        .get("lastUpdated")
        .or_else(|| root.get("startTime"))
        .and_then(parse_json_timestamp)
        .unwrap_or(fallback_ts);
    let mut had_events = false;

    for msg in messages {
        let Some(tokens) = msg.get("tokens").filter(|v| v.is_object()) else {
            continue;
        };
        let raw_input = json_u64(tokens, "input");
        let output = json_u64(tokens, "output");
        let cached = json_u64(tokens, "cached");
        let thoughts = json_u64(tokens, "thoughts");
        let tool = json_u64(tokens, "tool");
        if raw_input == 0 && output == 0 && cached == 0 && thoughts == 0 && tool == 0 {
            continue;
        }
        let uncached_input = raw_input.saturating_sub(cached).saturating_add(tool);
        let ts = msg
            .get("timestamp")
            .and_then(parse_json_timestamp)
            .unwrap_or(session_ts);
        let model = msg
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("gemini-2.5-pro")
            .to_owned();
        let cost_usd = estimate_cost_usd(&model, uncached_input, output, cached, 0, thoughts);
        let event = UsageEvent {
            timestamp: ts,
            model,
            input: uncached_input,
            output,
            cache_read: cached,
            cache_write: 0,
            reasoning: thoughts,
            cost_usd,
        };
        acc.record(&event, now_secs);
        had_events = true;
    }
    had_events
}

// ---------------------------------------------------------------------------
// Timestamp & pricing helpers (zero external dependencies)
// ---------------------------------------------------------------------------

fn json_u64(obj: &Value, key: &str) -> u64 {
    obj.get(key)
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
        .unwrap_or(0)
}

fn parse_json_timestamp(val: &Value) -> Option<u64> {
    if let Some(n) = val.as_u64() {
        return Some(normalize_unix_ts(n));
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f > 0.0
    {
        return Some(normalize_unix_ts(f as u64));
    }
    if let Some(s) = val.as_str() {
        return parse_timestamp_secs(s);
    }
    None
}

fn normalize_unix_ts(raw: u64) -> u64 {
    if raw > 10_000_000_000 {
        raw / 1_000
    } else {
        raw
    }
}

/// Parse an RFC3339 / ISO-8601 timestamp (`YYYY-MM-DD[T ]HH:MM:SS(.frac)?(Z|±HH:MM)`),
/// a date (`YYYY-MM-DD`), or a numeric Unix timestamp (seconds or milliseconds).
pub fn parse_timestamp_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse::<u64>().ok().map(normalize_unix_ts);
    }
    let bytes = s.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if bytes.len() == 10 {
        return u64::try_from(days.checked_mul(86_400)?).ok();
    }
    if bytes.len() < 19 || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour: i64 = s[11..13].parse().ok()?;
    let minute: i64 = s[14..16].parse().ok()?;
    let second: i64 = s[17..19].parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        rest = &after_dot[frac_len..];
    }
    let tz_offset_secs: i64 = if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        0
    } else if (rest.starts_with('+') || rest.starts_with('-')) && rest.len() >= 5 {
        let sign: i64 = if rest.starts_with('+') { 1 } else { -1 };
        let body = &rest[1..];
        let (tz_h, tz_m) = if body.len() >= 5 && body.as_bytes()[2] == b':' {
            (
                body[0..2].parse::<i64>().ok()?,
                body[3..5].parse::<i64>().ok()?,
            )
        } else if body.len() >= 4 {
            (
                body[0..2].parse::<i64>().ok()?,
                body[2..4].parse::<i64>().ok()?,
            )
        } else {
            return None;
        };
        sign * (tz_h * 3_600 + tz_m * 60)
    } else {
        0
    };
    let unix = days * 86_400 + hour * 3_600 + minute * 60 + second - tz_offset_secs;
    u64::try_from(unix).ok()
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Approximate API-equivalent USD cost for a single usage event (per 1M tokens).
pub fn estimate_cost_usd(
    model: &str,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    reasoning: u64,
) -> f64 {
    let m = model.to_ascii_lowercase();
    // (input, output, cache_read, cache_write) in USD per 1M tokens
    let (in_rate, out_rate, cr_rate, cw_rate) = if m.contains("opus") {
        if m.contains("4-5")
            || m.contains("4.5")
            || m.contains("4-6")
            || m.contains("4.6")
            || m.contains("5")
        {
            (5.0, 25.0, 0.50, 6.25)
        } else {
            (15.0, 75.0, 1.50, 18.75)
        }
    } else if m.contains("sonnet") {
        (3.0, 15.0, 0.30, 3.75)
    } else if m.contains("haiku") {
        if m.contains("4-5") || m.contains("4.5") {
            (1.0, 5.0, 0.10, 1.25)
        } else {
            (0.80, 4.0, 0.08, 1.0)
        }
    } else if m.contains("codex-mini") || m.contains("gpt-5-mini") || m.contains("gpt-4.1-mini") {
        (0.40, 1.60, 0.10, 0.40)
    } else if m.contains("gpt-5") || m.contains("codex") {
        (1.75, 14.0, 0.175, 1.75)
    } else if m.contains("o4-mini") || m.contains("o3-mini") {
        (1.10, 4.40, 0.275, 1.10)
    } else if m.contains("o3") || m.contains("gpt-4.1") {
        (2.0, 8.0, 0.50, 2.0)
    } else if m.contains("gpt-4o") {
        (2.50, 10.0, 1.25, 2.50)
    } else if m.contains("gemini") && m.contains("flash") {
        (0.30, 2.50, 0.075, 0.30)
    } else if m.contains("gemini") {
        (1.25, 10.0, 0.31, 1.25)
    } else if m.contains("deepseek") && m.contains("flash") {
        (0.28, 0.42, 0.028, 0.28)
    } else if m.contains("deepseek") {
        (0.55, 2.19, 0.14, 0.55)
    } else if m.contains("kimi") {
        (0.60, 2.50, 0.15, 0.60)
    } else if m.contains("glm") || m.contains("minimax") {
        (0.40, 1.60, 0.10, 0.40)
    } else if m.contains("qwen") {
        (0.30, 1.20, 0.075, 0.30)
    } else {
        (2.0, 10.0, 0.20, 2.50)
    };

    const PER_M: f64 = 1_000_000.0;
    (input as f64 * in_rate
        + output.saturating_add(reasoning) as f64 * out_rate
        + cache_read as f64 * cr_rate
        + cache_write as f64 * cw_rate)
        / PER_M
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Compact human-readable token formatter (`1.2B`, `45.3M`, `812K`, `420`).
pub fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.2}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 10_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.2}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 10_000 {
        format!("{}K", (tokens + 500) / 1_000)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Format a reset countdown relative to `now_secs` (e.g. `"2h 14m"`, `"3d 5h"`, `"now"`).
pub fn format_reset_countdown(resets_at_unix: u64, now_secs: u64) -> String {
    let remaining = resets_at_unix.saturating_sub(now_secs);
    if remaining < 60 {
        "now".to_owned()
    } else if remaining < 3_600 {
        format!("{}m", remaining / 60)
    } else if remaining < 86_400 {
        format!("{}h {:02}m", remaining / 3_600, (remaining % 3_600) / 60)
    } else {
        format!("{}d {}h", remaining / 86_400, (remaining % 86_400) / 3_600)
    }
}

#[cfg(test)]
#[path = "tests/harness_usage.rs"]
mod tests;
