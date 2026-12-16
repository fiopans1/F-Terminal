use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-harness-usage-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn parses_iso8601_and_unix_timestamps() {
    assert_eq!(
        parse_timestamp_secs("2026-01-01T00:00:00Z"),
        Some(1_767_225_600)
    );
    assert_eq!(
        parse_timestamp_secs("2026-01-01T02:00:00.512+02:00"),
        Some(1_767_225_600)
    );
    assert_eq!(
        parse_timestamp_secs("2025-12-31T19:00:00-05:00"),
        Some(1_767_225_600)
    );
    assert_eq!(
        parse_timestamp_secs("2024-02-29T12:00:00Z"),
        Some(1_709_208_000)
    );
    assert_eq!(parse_timestamp_secs("2026-01-01"), Some(1_767_225_600));
    assert_eq!(parse_timestamp_secs("1767225600"), Some(1_767_225_600));
    assert_eq!(parse_timestamp_secs("1767225600123"), Some(1_767_225_600));
    assert_eq!(parse_timestamp_secs(""), None);
    assert_eq!(parse_timestamp_secs("not-a-timestamp"), None);
}

#[test]
fn parses_antigravity_usage_json_with_multiple_model_groups() {
    let now = parse_timestamp_secs("2026-12-06T00:05:00Z").unwrap();
    let sample = r#"{
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Gemini Models",
                        "buckets": [
                            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.82, "reset_time": "2026-12-12T21:59:25Z"},
                            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.30, "reset_time": "2026-12-06T02:59:25Z"}
                        ]
                    },
                    {
                        "name": "Claude and GPT models",
                        "buckets": [
                            {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.50, "reset_time": "2026-12-12T21:01:52Z"},
                            {"id": "3p-5h", "window": "5h", "remaining_fraction": 0.0, "reset_time": "2026-12-06T02:01:52Z"}
                        ]
                    }
                ]
            }
        }
    }"#;

    let mut acc = ScanAccumulator::default();
    assert!(parse_antigravity_usage_json(sample, now, &mut acc));
    assert_eq!(acc.live_plan.as_deref(), Some("Antigravity"));
    assert_eq!(acc.live_quotas.len(), 4);

    // Within each group, 5h is sorted before 7d
    assert_eq!(acc.live_quotas[0].label, "Gemini · 5h");
    assert!((acc.live_quotas[0].used_percent - 70.0).abs() < 0.01);
    assert!(acc.live_quotas[0].live);
    assert!(acc.live_quotas[0].resets_at_unix.is_some());

    assert_eq!(acc.live_quotas[1].label, "Gemini · 7d");
    assert!((acc.live_quotas[1].used_percent - 18.0).abs() < 0.01);

    assert_eq!(acc.live_quotas[2].label, "Claude & GPT · 5h");
    assert!((acc.live_quotas[2].used_percent - 100.0).abs() < 0.01);
    assert!(acc.live_quotas[2].detail.contains("limit reached"));

    assert_eq!(acc.live_quotas[3].label, "Claude & GPT · 7d");
    assert!((acc.live_quotas[3].used_percent - 50.0).abs() < 0.01);
}

#[test]
fn parses_opencode_go_usage_json_live_and_dollar_variants() {
    let now = parse_timestamp_secs("2026-12-06T00:00:00Z").unwrap();

    let live_v2 = r#"{
        "usage": {
            "rolling": {"status": "ok", "percent": 15, "resetsAt": "2026-12-06T03:00:00.000Z"},
            "weekly": {"status": "ok", "percent": 42, "resetsAt": "2026-12-07T00:00:00.000Z"},
            "monthly": {"status": "ok", "percent": 23, "resetsAt": "2026-12-12T11:29:55.000Z"}
        }
    }"#;
    let quotas = parse_opencode_go_usage_json(live_v2, now).expect("parsed live v2");
    assert_eq!(quotas.len(), 3);
    assert_eq!(quotas[0].label, "5h rolling");
    assert!((quotas[0].used_percent - 15.0).abs() < 0.01);
    assert!(quotas[0].resets_at_unix.is_some());
    assert_eq!(quotas[1].label, "7d weekly");
    assert!((quotas[1].used_percent - 42.0).abs() < 0.01);
    assert_eq!(quotas[2].label, "30d monthly");
    assert!((quotas[2].used_percent - 23.0).abs() < 0.01);

    let dollar_variant = r#"{
        "rollingUsage": {"usageDollars": 2.4, "limitDollars": 12.0, "usagePercent": 20.0, "resetInSec": 3600},
        "weeklyUsage": {"usageDollars": 9.0, "limitDollars": 30.0, "usagePercent": 30.0, "resetInSec": 86400}
    }"#;
    let alt = parse_opencode_go_usage_json(dollar_variant, now).expect("parsed dollar variant");
    assert_eq!(alt.len(), 2);
    assert_eq!(alt[0].detail, "$2.40 / $12.00");
    assert_eq!(alt[0].resets_at_unix, Some(now + 3_600));
}

#[test]
fn parses_opencode_tsv_row_and_auth_export() {
    let row =
        "ses_123\t1796500599344\tdeepseek-v4.1-flash\topencode-go\t3002\t170\t351\t59904\t0\t0";
    let (event, sid, is_go) = parse_opencode_tsv_row(row).expect("parsed v2 tsv row");
    assert_eq!(sid, "ses_123");
    assert!(is_go);
    assert_eq!(event.timestamp, 1_796_500_599);
    assert_eq!(event.model, "deepseek-v4.1-flash");
    assert_eq!(event.input, 3_002);
    assert_eq!(event.output, 170);
    assert_eq!(event.reasoning, 351);
    assert_eq!(event.cache_read, 59_904);
    assert!(event.cost_usd > 0.0);

    let auth_json = r#"[
        {"id": "1", "integrationID": "github-copilot", "label": "OAuth", "active": true, "value": {"access": "gh_tok"}},
        {"id": "2", "integrationID": "opencode", "label": "ORG1", "active": true, "value": {"access": "oc_tok", "metadata": {"orgName": "TEAM_X"}}}
    ]"#;
    let (tok, org) = parse_opencode_auth_export(auth_json).expect("found opencode token");
    assert_eq!(tok, "oc_tok");
    assert_eq!(org.as_deref(), Some("TEAM_X"));
}

#[test]
fn parses_opencode_stats_json_fallback() {
    let now = 1_796_515_500;
    let sample = r#"{
        "sessions": 12,
        "models": [
            {
                "model": {"id": "kimi-k3.1-pro", "providerID": "opencode-go"},
                "steps": 44,
                "tokens": {"input": 5000, "output": 15000, "reasoning": 10000, "cache": {"read": 2000000, "write": 100000}},
                "cost": 0
            }
        ]
    }"#;
    let mut acc = ScanAccumulator::default();
    let mut saw_go = false;
    assert!(parse_opencode_stats_json(
        sample,
        now,
        &mut acc,
        &mut saw_go
    ));
    assert!(saw_go);
    assert_eq!(acc.sessions_30d, 12);
    assert_eq!(acc.window_30d.messages, 44);
    assert_eq!(acc.window_30d.cache_read, 2_000_000);
    assert!(acc.window_30d.estimated_cost_usd > 0.0);
}

#[test]
fn claude_scanner_deduplicates_message_ids_and_buckets_windows() {
    let root = temp_dir("claude");
    let proj = root.join("projects").join("demo-repo");
    fs::create_dir_all(&proj).unwrap();

    let now = parse_timestamp_secs("2026-06-15T12:00:00Z").unwrap();
    let jsonl = "\
{\"type\":\"user\",\"timestamp\":\"2026-06-15T11:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n\
{\"type\":\"assistant\",\"timestamp\":\"2026-06-15T11:00:05Z\",\"message\":{\"id\":\"msg_01\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":50,\"cache_read_input_tokens\":9000,\"cache_creation_input_tokens\":0}}}\n\
{\"type\":\"assistant\",\"timestamp\":\"2026-06-15T11:00:08Z\",\"message\":{\"id\":\"msg_01\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":400,\"cache_read_input_tokens\":9000,\"cache_creation_input_tokens\":0}}}\n\
{\"type\":\"assistant\",\"timestamp\":\"2026-06-13T10:00:00Z\",\"message\":{\"id\":\"msg_02\",\"model\":\"claude-opus-4-6\",\"usage\":{\"input_tokens\":2000,\"output_tokens\":500,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":1000}}}\n\
{\"type\":\"assistant\",\"timestamp\":\"2026-05-25T10:00:00Z\",\"message\":{\"id\":\"msg_03\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":3000,\"output_tokens\":600,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}}}\n\
{\"type\":\"assistant\",\"timestamp\":\"2026-04-01T10:00:00Z\",\"message\":{\"id\":\"msg_old\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":99999,\"output_tokens\":99999}}}\n";

    fs::write(proj.join("session-1.jsonl"), jsonl).unwrap();

    let acc = scan_claude_dirs(std::slice::from_ref(&root), now);
    assert_eq!(acc.source, Some(UsageSource::LocalLogs));
    assert_eq!(acc.sessions_30d, 1);

    assert_eq!(acc.window_5h.messages, 1);
    assert_eq!(acc.window_5h.input, 1_000);
    assert_eq!(acc.window_5h.output, 400);
    assert_eq!(acc.window_5h.cache_read, 9_000);
    let hit = acc.window_5h.cache_hit_ratio().unwrap();
    assert!((hit - 0.9).abs() < 0.001);

    assert_eq!(acc.window_7d.messages, 2);
    assert_eq!(acc.window_7d.input, 3_000);
    assert_eq!(acc.window_7d.output, 900);
    assert_eq!(acc.window_7d.cache_write, 1_000);

    assert_eq!(acc.window_30d.messages, 3);
    assert_eq!(acc.window_30d.input, 6_000);
    assert_eq!(acc.window_30d.output, 1_500);
    assert!(acc.window_30d.estimated_cost_usd > 0.0);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn claude_scanner_falls_back_to_stats_cache() {
    let root = temp_dir("claude-cache");
    let now = parse_timestamp_secs("2026-06-15T12:00:00Z").unwrap();
    let stats = r#"{
        "lastComputedDate": "2026-06-15",
        "modelUsage": {
            "claude-sonnet-4-5": {
                "inputTokens": 50000,
                "outputTokens": 12000,
                "cacheReadInputTokens": 400000,
                "cacheCreationInputTokens": 10000
            }
        }
    }"#;
    fs::write(root.join("stats-cache.json"), stats).unwrap();

    let acc = scan_claude_dirs(std::slice::from_ref(&root), now);
    assert_eq!(acc.source, Some(UsageSource::StatsCache));
    assert_eq!(acc.window_30d.input, 50_000);
    assert_eq!(acc.window_30d.output, 12_000);
    assert_eq!(acc.window_30d.cache_read, 400_000);
    assert_eq!(acc.window_30d.cache_write, 10_000);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn codex_scanner_reads_live_rate_limits_and_avoids_double_counting() {
    let root = temp_dir("codex");
    let sess = root.join("sessions").join("2026").join("06").join("15");
    fs::create_dir_all(&sess).unwrap();

    let now = parse_timestamp_secs("2026-06-15T12:00:00Z").unwrap();
    let reset_5h = now + 7_200;
    let reset_7d = now + 259_200;

    let line0 = r#"{"type":"turn_context","timestamp":"2026-06-15T11:30:00Z","payload":{"model":"gpt-5-codex"}}"#;
    let line1 = format!(
        r#"{{"type":"event_msg","timestamp":"2026-06-15T11:31:00Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":500}},"last_token_usage":{{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":500}}}},"rate_limits":{{"plan_type":"plus","primary":{{"used_percent":25,"window_minutes":300,"resets_at":{reset_5h}}},"secondary":{{"used_percent":40,"window_minutes":10080,"resets_at":{reset_7d}}}}}}}}}"#
    );
    let line2 = format!(
        r#"{{"type":"event_msg","timestamp":"2026-06-15T11:31:05Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":500}},"last_token_usage":{{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":500}}}},"rate_limits":{{"plan_type":"plus","primary":{{"used_percent":27,"window_minutes":300,"resets_at":{reset_5h}}},"secondary":{{"used_percent":41,"window_minutes":10080,"resets_at":{reset_7d}}}}}}}}}"#
    );
    let line3 = format!(
        r#"{{"type":"event_msg","timestamp":"2026-06-15T11:45:00Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":15000,"cached_input_tokens":11000,"output_tokens":2500,"reasoning_output_tokens":700}}}},"rate_limits":{{"plan_type":"plus","primary":{{"used_percent":42,"window_minutes":300,"resets_at":{reset_5h}}},"secondary":{{"used_percent":55,"window_minutes":10080,"resets_at":{reset_7d}}}}}}}}}"#
    );
    let jsonl = format!("{line0}\n{line1}\n{line2}\n{line3}\n");
    fs::write(sess.join("rollout-001.jsonl"), jsonl).unwrap();

    let acc = scan_codex_dir(&root, now);
    assert_eq!(acc.sessions_30d, 1);
    assert_eq!(acc.window_5h.messages, 2);
    assert_eq!(acc.window_5h.input, 4_000);
    assert_eq!(acc.window_5h.cache_read, 11_000);
    assert_eq!(acc.window_5h.output, 1_800);
    assert_eq!(acc.window_5h.reasoning, 700);
    assert_eq!(acc.window_5h.total_tokens(), 17_500);

    assert_eq!(acc.live_plan.as_deref(), Some("ChatGPT Plus"));
    assert_eq!(acc.live_quotas.len(), 2);
    assert!((acc.live_quotas[0].used_percent - 42.0).abs() < 0.01);
    assert_eq!(acc.live_quotas[0].resets_at_unix, Some(reset_5h));
    assert!(acc.live_quotas[0].live);
    assert!((acc.live_quotas[1].used_percent - 55.0).abs() < 0.01);
    assert_eq!(acc.live_quotas[1].label, "7d weekly");

    let after_reset = scan_codex_dir(&root, reset_5h + 60);
    assert_eq!(after_reset.live_quotas[0].used_percent, 0.0);
    assert_eq!(after_reset.live_quotas[0].resets_at_unix, None);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn opencode_legacy_json_message_parser_reads_assistant_rows() {
    let root = temp_dir("opencode");
    let msg_dir = root.join("storage").join("message").join("ses_abc");
    fs::create_dir_all(&msg_dir).unwrap();

    let now = parse_timestamp_secs("2026-06-15T12:00:00Z").unwrap();
    let created_ms = (now - 1_800) * 1_000;

    let user_msg =
        format!(r#"{{"role":"user","sessionID":"ses_abc","time":{{"created":{created_ms}}}}}"#);
    let asst_msg = format!(
        r#"{{
            "role": "assistant",
            "sessionID": "ses_abc",
            "modelID": "claude-sonnet-4-5",
            "cost": 0.42,
            "time": {{"created": {created_ms}, "completed": {created_ms}}},
            "tokens": {{"input": 4000, "output": 1200, "reasoning": 300, "cache": {{"read": 20000, "write": 1000}}}}
        }}"#
    );
    fs::write(msg_dir.join("msg_1.json"), user_msg).unwrap();
    fs::write(msg_dir.join("msg_2.json"), asst_msg).unwrap();

    let acc = scan_opencode(std::slice::from_ref(&root), None, now);
    assert_eq!(acc.source, Some(UsageSource::LocalLogs));
    assert_eq!(acc.sessions_30d, 1);
    assert_eq!(acc.window_5h.messages, 1);
    assert_eq!(acc.window_5h.input, 4_000);
    assert_eq!(acc.window_5h.output, 1_200);
    assert_eq!(acc.window_5h.reasoning, 300);
    assert_eq!(acc.window_5h.cache_read, 20_000);
    assert_eq!(acc.window_5h.cache_write, 1_000);
    assert!((acc.window_5h.estimated_cost_usd - 0.42).abs() < 0.0001);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gemini_scanner_parses_session_json() {
    let root = temp_dir("gemini");
    let chats = root.join("tmp").join("hash123").join("chats");
    fs::create_dir_all(&chats).unwrap();

    let now = parse_timestamp_secs("2026-06-15T12:00:00Z").unwrap();
    let session = r#"{
        "startTime": "2026-06-15T10:00:00Z",
        "messages": [
            {"role": "user", "content": "explain"},
            {
                "role": "gemini",
                "model": "gemini-2.5-pro",
                "timestamp": "2026-06-15T10:05:00Z",
                "tokens": {"input": 12000, "output": 800, "cached": 7000, "thoughts": 400, "tool": 500}
            }
        ]
    }"#;
    fs::write(chats.join("session-2026-06-15.json"), session).unwrap();

    let acc = scan_gemini_dir(&root, now);
    assert_eq!(acc.source, Some(UsageSource::LocalLogs));
    assert_eq!(acc.sessions_30d, 1);
    assert_eq!(acc.window_5h.input, 5_500);
    assert_eq!(acc.window_5h.cache_read, 7_000);
    assert_eq!(acc.window_5h.output, 800);
    assert_eq!(acc.window_5h.reasoning, 400);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn custom_subscription_config_builds_quota_windows() {
    let mut acc = ScanAccumulator::default();
    let now = 1_767_225_600;
    acc.record(
        &UsageEvent {
            timestamp: now - 600,
            model: "claude-sonnet-4-5".into(),
            input: 1_000_000,
            output: 200_000,
            cache_read: 8_800_000,
            cache_write: 0,
            reasoning: 0,
            cost_usd: 40.0,
        },
        now,
    );
    let sub = SubscriptionConfig {
        plan: Some("Max 5x".into()),
        monthly_cost_usd: Some(100.0),
        window_5h_tokens: Some(20_000_000),
        weekly_tokens: Some(100_000_000),
        monthly_budget_usd: Some(200.0),
    };
    let h = build_harness("claude", "Claude Code", "C", true, acc, Some(&sub), None);
    assert_eq!(h.plan.as_deref(), Some("Max 5x"));
    assert_eq!(h.monthly_cost_usd, Some(100.0));
    assert_eq!(h.quotas.len(), 3);
    assert!(!h.quotas[0].live);
    assert!((h.quotas[0].used_percent - 50.0).abs() < 0.01);
    assert!((h.quotas[1].used_percent - 10.0).abs() < 0.01);
    assert!((h.quotas[2].used_percent - 20.0).abs() < 0.01);
}

#[test]
fn formats_tokens_and_reset_countdowns() {
    assert_eq!(format_tokens(420), "420");
    assert_eq!(format_tokens(1_500), "1.5K");
    assert_eq!(format_tokens(45_400), "45K");
    assert_eq!(format_tokens(2_340_000), "2.34M");
    assert_eq!(format_tokens(42_500_000), "42.5M");
    assert_eq!(format_tokens(1_250_000_000), "1.25B");

    assert_eq!(format_reset_countdown(1_000, 1_000), "now");
    assert_eq!(format_reset_countdown(2_500, 1_000), "25m");
    assert_eq!(format_reset_countdown(9_040, 1_000), "2h 14m");
    assert_eq!(format_reset_countdown(271_000, 1_000), "3d 3h");
}

#[test]
fn parses_claude_credentials_auth_status_and_oauth_usage() {
    let creds = r#"{
        "claudeAiOauth": {
            "accessToken": "sk-ant-oat01-secret",
            "expiresAt": 1796600000000,
            "subscriptionType": "max",
            "rateLimitTier": "default_claude_max_5x"
        }
    }"#;
    let parsed = parse_claude_credentials_json(creds).expect("parsed claude credentials");
    assert_eq!(parsed.access_token.as_deref(), Some("sk-ant-oat01-secret"));
    assert_eq!(parsed.expires_at_secs, Some(1_796_600_000));
    assert_eq!(parsed.plan.as_deref(), Some("Claude Max 5x"));

    assert_eq!(
        format_claude_plan(Some("max"), Some("default_claude_max_20x")).as_deref(),
        Some("Claude Max 20x")
    );
    assert_eq!(
        format_claude_plan(Some("pro"), None).as_deref(),
        Some("Claude Pro")
    );

    let auth_status = r#"{"loggedIn": true, "subscriptionType": "pro", "authMethod": "claude.ai"}"#;
    assert_eq!(
        parse_claude_auth_status_json(auth_status).as_deref(),
        Some("Claude Pro")
    );
    assert_eq!(
        parse_claude_auth_status_json(r#"{"loggedIn": false, "subscriptionType": "pro"}"#),
        None
    );

    let now = parse_timestamp_secs("2026-12-06T00:00:00Z").unwrap();
    let usage = r#"{
        "five_hour": {"utilization": 33.0, "resets_at": "2026-12-06T04:00:00Z"},
        "seven_day": {"utilization": 13.5, "resets_at": "2026-12-12T00:00:00Z"},
        "seven_day_sonnet": {"utilization": 4.0, "resets_at": "2026-12-12T00:00:00Z"},
        "seven_day_opus": null,
        "extra_usage": {"is_enabled": true, "utilization": 25.0, "used_credits": 1250, "monthly_limit": 5000}
    }"#;
    let quotas = parse_claude_oauth_usage_json(usage, now).expect("parsed claude oauth usage");
    assert_eq!(quotas.len(), 4);
    assert_eq!(quotas[0].label, "5h session");
    assert!((quotas[0].used_percent - 33.0).abs() < 0.01);
    assert!(quotas[0].live);
    assert!(quotas[0].detail.contains("67% remaining"));
    assert_eq!(quotas[1].label, "7d weekly");
    assert_eq!(quotas[2].label, "7d Sonnet");
    assert_eq!(quotas[3].label, "Extra usage");
    assert!((quotas[3].used_percent - 25.0).abs() < 0.01);

    // Expired cached window resets cleanly to 0%
    let refreshed = refresh_cached_quotas(&quotas, quotas[0].resets_at_unix.unwrap() + 10);
    assert_eq!(refreshed[0].used_percent, 0.0);
    assert_eq!(refreshed[0].resets_at_unix, None);
    assert_eq!(refreshed[0].detail, "Window reset");
    assert!((refreshed[1].used_percent - 13.5).abs() < 0.01);
}

#[test]
fn parses_codex_auth_wham_usage_and_app_server_rate_limits() {
    let chatgpt_auth = r#"{
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "eyJ-codex-token",
            "account_id": "org-123"
        }
    }"#;
    let (tok, acct) = parse_codex_auth_json(chatgpt_auth).expect("parsed chatgpt auth");
    assert_eq!(tok, "eyJ-codex-token");
    assert_eq!(acct.as_deref(), Some("org-123"));

    let apikey_auth = r#"{"auth_mode": "apikey", "OPENAI_API_KEY": "sk-123"}"#;
    assert_eq!(parse_codex_auth_json(apikey_auth), None);

    let now = 1_786_500_000;
    let wham = format!(
        r#"{{
            "plan_type": "pro",
            "rate_limit": {{
                "primary_window": {{"used_percent": 32, "limit_window_seconds": 18000, "reset_at": {}}},
                "secondary_window": {{"used_percent": 12, "limit_window_seconds": 604800, "reset_at": {}}}
            }},
            "additional_rate_limits": [
                {{
                    "id": "codex-spark",
                    "title": "Codex Spark 5h",
                    "primary_window": {{"used_percent": 5, "limit_window_seconds": 18000, "reset_after_seconds": 9000}}
                }}
            ],
            "code_review_rate_limit": {{
                "primary_window": {{"used_percent": 10, "limit_window_seconds": 604800, "reset_at": {}}}
            }}
        }}"#,
        now + 7_200,
        now + 400_000,
        now + 400_000
    );
    let (plan, quotas) = parse_codex_wham_usage_json(&wham, now).expect("parsed wham usage");
    assert_eq!(plan.as_deref(), Some("ChatGPT Pro"));
    assert_eq!(quotas.len(), 4);
    assert_eq!(quotas[0].label, "5h session");
    assert!((quotas[0].used_percent - 32.0).abs() < 0.01);
    assert_eq!(quotas[1].label, "7d weekly");
    assert_eq!(quotas[2].label, "Codex Spark 5h");
    assert_eq!(quotas[2].resets_at_unix, Some(now + 9_000));
    assert_eq!(quotas[3].label, "Code Review");

    let rpc_resp = format!(
        r#"{{"jsonrpc":"2.0","id":2,"result":{{"rateLimits":{{"planType":"plus","primary":{{"usedPercent":45,"windowDurationMins":300,"resetsAt":{}}},"secondary":{{"usedPercent":20,"windowDurationMins":10080,"resetsAt":{}}}}}}}}}"#,
        now + 3_600,
        now + 300_000
    );
    let (rpc_plan, rpc_quotas) =
        parse_codex_app_server_rate_limits(&rpc_resp, now).expect("parsed rpc rateLimits");
    assert_eq!(rpc_plan.as_deref(), Some("ChatGPT Plus"));
    assert_eq!(rpc_quotas.len(), 2);
    assert!((rpc_quotas[0].used_percent - 45.0).abs() < 0.01);
    assert!((rpc_quotas[1].used_percent - 20.0).abs() < 0.01);
}

#[test]
fn parses_gemini_oauth_load_code_assist_and_quota_buckets() {
    let now = parse_timestamp_secs("2026-12-06T00:00:00Z").unwrap();
    let fresh_creds = format!(
        r#"{{"access_token": "ya29.fresh", "expiry_date": {}}}"#,
        (now + 1_800) * 1_000
    );
    assert_eq!(
        parse_gemini_oauth_creds_json(&fresh_creds, now).as_deref(),
        Some("ya29.fresh")
    );
    let expired_creds = format!(
        r#"{{"access_token": "ya29.old", "expiry_date": {}}}"#,
        (now - 60) * 1_000
    );
    assert_eq!(parse_gemini_oauth_creds_json(&expired_creds, now), None);

    let load_resp = r#"{
        "cloudaicompanionProject": "proj-demo-123",
        "currentTier": {"id": "standard-tier", "name": "Google AI Pro"}
    }"#;
    let (project, tier) = parse_gemini_load_code_assist_json(load_resp);
    assert_eq!(project.as_deref(), Some("proj-demo-123"));
    assert_eq!(tier.as_deref(), Some("Google AI Pro"));

    let quota_resp = r#"{
        "buckets": [
            {"modelId": "gemini-2.5-flash", "remainingFraction": 0.90, "resetTime": "2026-12-06T12:00:00Z"},
            {"modelId": "gemini-2.5-pro", "remainingFraction": 0.65, "resetTime": "2026-12-06T12:00:00Z"},
            {"modelId": "gemini-3-pro-preview", "remainingFraction": 0.40, "resetTime": "2026-12-06T08:00:00Z"},
            {"modelId": "gemini-2.5-flash-lite", "remainingFraction": 1.0, "resetTime": "2026-12-06T12:00:00Z"}
        ]
    }"#;
    let quotas = parse_gemini_quota_json(quota_resp, now).expect("parsed gemini quotas");
    assert_eq!(quotas.len(), 3);
    // Ordered Pro -> Flash -> Lite; Pro takes tightest remaining (0.40 -> 60% used)
    assert_eq!(quotas[0].label, "Gemini Pro");
    assert!((quotas[0].used_percent - 60.0).abs() < 0.01);
    assert_eq!(quotas[1].label, "Gemini Flash");
    assert!((quotas[1].used_percent - 10.0).abs() < 0.01);
    assert_eq!(quotas[2].label, "Gemini Lite");
    assert!((quotas[2].used_percent - 0.0).abs() < 0.01);
}

#[test]
fn parses_copilot_hosts_and_monthly_usage_snapshots() {
    let hosts = r#"{
        "github.com:Iv1.abc": {"user": "octocat", "oauth_token": "ghu_secret_token"}
    }"#;
    assert_eq!(
        parse_copilot_hosts_json(hosts).as_deref(),
        Some("ghu_secret_token")
    );

    let now = parse_timestamp_secs("2026-12-06T00:00:00Z").unwrap();
    let usage = r#"{
        "copilot_plan": "individual",
        "quota_reset_date_utc": "2027-01-01T00:00:00Z",
        "quota_snapshots": {
            "premium_interactions": {"entitlement": 300, "remaining": 210, "percent_remaining": 70.0, "unlimited": false},
            "chat": {"entitlement": 0, "remaining": 0, "percent_remaining": 100.0, "unlimited": true},
            "completions": {"entitlement": 0, "remaining": 0, "percent_remaining": 100.0, "unlimited": true}
        }
    }"#;
    let (plan, quotas) = parse_copilot_usage_json(usage, now).expect("parsed copilot usage");
    assert_eq!(plan.as_deref(), Some("Copilot Pro"));
    assert_eq!(quotas.len(), 1);
    assert_eq!(quotas[0].label, "Premium requests");
    assert!((quotas[0].used_percent - 30.0).abs() < 0.01);
    assert_eq!(quotas[0].detail, "210/300 left (70%)");
    assert!(quotas[0].resets_at_unix.is_some());

    let all_unlimited = r#"{
        "copilot_plan": "enterprise",
        "quota_reset_date_utc": "2027-01-01T00:00:00Z",
        "quota_snapshots": {
            "chat": {"unlimited": true},
            "completions": {"unlimited": true}
        }
    }"#;
    let (ent_plan, ent_quotas) =
        parse_copilot_usage_json(all_unlimited, now).expect("parsed unlimited copilot");
    assert_eq!(ent_plan.as_deref(), Some("Copilot Enterprise"));
    assert_eq!(ent_quotas.len(), 1);
    assert_eq!(ent_quotas[0].detail, "Unlimited on current plan");
}

#[test]
fn extracts_semver_tokens_and_validates_headers_and_keys() {
    assert_eq!(
        extract_semver_token("2.1.92 (Claude Code)").as_deref(),
        Some("2.1.92")
    );
    assert_eq!(extract_semver_token("v1.4.0").as_deref(), Some("1.4.0"));
    assert_eq!(extract_semver_token("no-version-here"), None);

    assert!(is_safe_header_value("abc-123.token"));
    assert!(!is_safe_header_value(""));
    assert!(!is_safe_header_value("tok\nEvil: header"));
    assert!(!is_safe_header_value("tok\r\nEvil: header"));

    assert_eq!(normalize_harness_key("github-copilot"), "copilot");
    assert_eq!(normalize_harness_key("gh-copilot"), "copilot");
    assert_eq!(normalize_harness_key("kiro-cli"), "kiro");
    assert_eq!(normalize_harness_key("central"), "junie");
    assert_eq!(normalize_harness_key("jetbrains-junie"), "junie");
    assert_eq!(normalize_harness_key("jetbrains-ai"), "junie");
}

#[test]
fn opencode_auth_candidates_prioritize_active_go_and_skip_generic_labels() {
    let raw_export = r#"INFO Checking accounts...
    [
        {"id": "0", "integrationID": "opencode", "label": "Broken", "active": true, "value": {}},
        {"id": "1", "integrationID": "opencode", "label": "OpenCode", "active": true, "value": {"type": "api", "key": "sk-active-oc"}},
        {"id": "2", "integrationID": "opencode-go", "label": "ACME", "active": true, "value": {"type": "api", "key": "sk-active-go"}},
        {"id": "3", "integrationID": "opencode", "label": "Old", "active": false, "value": {"key": "sk-inactive"}}
    ]"#;
    let candidates = parse_opencode_auth_export_candidates(raw_export);
    assert_eq!(candidates.len(), 3);
    assert_eq!(candidates[0].0, "sk-active-go");
    assert_eq!(candidates[0].1.as_deref(), Some("ACME"));
    assert_eq!(candidates[1].0, "sk-active-oc");
    assert_eq!(candidates[1].1, None);
    assert_eq!(candidates[2].0, "sk-inactive");

    assert_eq!(format_opencode_go_plan(None), "OpenCode Go");
    assert_eq!(format_opencode_go_plan(Some("OpenCode")), "OpenCode Go");
    assert_eq!(format_opencode_go_plan(Some("ACME")), "OpenCode Go · ACME");

    let auth_file = r#"{
        "opencode": {"type": "api", "key": "sk-zen"},
        "opencode-go": {"type": "api", "key": "sk-go"}
    }"#;
    assert_eq!(
        parse_opencode_auth_file_candidates(auth_file),
        vec!["sk-go".to_owned(), "sk-zen".to_owned()]
    );
}

#[test]
fn parses_central_limit_json_with_string_credits_and_top_up() {
    let now = parse_timestamp_secs("2026-12-16T17:00:00Z").unwrap();
    let sample = r#"{
        "email": "dev@example.com",
        "licenseName": "Acme Corp",
        "managed": false,
        "usedDollars": "19.49",
        "maxDollars": "20.00",
        "tariffQuota": {
            "current": "19.49",
            "maximum": "20.00",
            "available": "0.51"
        },
        "topUpQuota": {
            "current": "0.00",
            "maximum": "0.00",
            "available": "0.00"
        },
        "refillLast": 1796083200000,
        "refillNext": 1798761599999
    }"#;

    let (plan, quotas) = parse_central_limit_json(sample, now).expect("parsed central limit");
    assert_eq!(plan.as_deref(), Some("JetBrains AI · Acme Corp"));
    assert_eq!(quotas.len(), 1);
    assert_eq!(quotas[0].label, "Monthly quota");
    assert!((quotas[0].used_percent - 97.45).abs() < 0.05);
    assert_eq!(
        quotas[0].detail,
        "51K / 2.00M tok left (0.51 / 20.00 credits)"
    );
    assert_eq!(quotas[0].resets_at_unix, Some(1_798_761_599));
    assert!(quotas[0].live);

    let with_topup = r#"{
        "licenseName": "AI Ultimate",
        "usedDollars": "35.00",
        "maxDollars": "35.00",
        "tariffQuota": {"current": "35.00", "maximum": "35.00", "available": "0.00"},
        "topUpQuota": {"current": "2.50", "maximum": "10.00", "available": "7.50"},
        "refillNext": 1798761599999
    }"#;
    let (u_plan, u_quotas) = parse_central_limit_json(with_topup, now).expect("parsed topup");
    assert_eq!(u_plan.as_deref(), Some("JetBrains AI Ultimate"));
    assert_eq!(u_quotas.len(), 2);
    assert!((u_quotas[0].used_percent - 100.0).abs() < 0.01);
    assert!(u_quotas[0].detail.contains("limit reached"));
    assert_eq!(u_quotas[1].label, "Top-up quota");
    assert!((u_quotas[1].used_percent - 25.0).abs() < 0.01);
    assert_eq!(
        u_quotas[1].detail,
        "750K / 1.00M tok left (7.50 / 10.00 credits)"
    );
}

#[test]
fn parses_jetbrains_ide_quota_xml_and_handles_reset_or_expired_license() {
    let xml = r#"<application>
  <component name="AIAssistantQuotaManager2">
    <option name="nextRefill" value="{&#10;    &quot;type&quot;: &quot;Known&quot;,&#10;    &quot;next&quot;: &quot;2026-10-18T08:00:51.562Z&quot;,&#10;    &quot;tariff&quot;: {&#10;        &quot;amount&quot;: &quot;2000000&quot;,&#10;        &quot;duration&quot;: &quot;PT720H&quot;&#10;    }&#10;}" />
    <option name="quotaInfo" value="{&#10;    &quot;type&quot;: &quot;Available&quot;,&#10;    &quot;current&quot;: &quot;173226.29&quot;,&#10;    &quot;maximum&quot;: &quot;2000000&quot;,&#10;    &quot;until&quot;: &quot;2027-04-17T21:00:00Z&quot;,&#10;    &quot;tariffQuota&quot;: {&#10;        &quot;current&quot;: &quot;173226.29&quot;,&#10;        &quot;maximum&quot;: &quot;2000000&quot;,&#10;        &quot;available&quot;: &quot;1826773.71&quot;&#10;    },&#10;    &quot;topUpQuota&quot;: {&#10;        &quot;current&quot;: &quot;0&quot;,&#10;        &quot;maximum&quot;: &quot;0&quot;,&#10;        &quot;available&quot;: &quot;0&quot;&#10;    }&#10;}" />
  </component>
</application>"#;

    let before_refill = parse_timestamp_secs("2026-10-01T00:00:00Z").unwrap();
    let (plan, quotas) = parse_jetbrains_quota_xml(xml, before_refill).expect("parsed ide xml");
    assert_eq!(plan.as_deref(), Some("JetBrains AI"));
    assert_eq!(quotas.len(), 1);
    assert!((quotas[0].used_percent - 8.66).abs() < 0.05);
    assert_eq!(
        quotas[0].detail,
        "1.83M / 2.00M tok left (18.27 / 20.00 credits)"
    );
    assert!(quotas[0].resets_at_unix.is_some());

    let after_refill = parse_timestamp_secs("2026-12-01T00:00:00Z").unwrap();
    let (_, reset_quotas) = parse_jetbrains_quota_xml(xml, after_refill).expect("parsed reset xml");
    assert_eq!(reset_quotas[0].used_percent, 0.0);
    assert_eq!(reset_quotas[0].detail, "Window reset");
    assert_eq!(reset_quotas[0].resets_at_unix, None);

    let after_license_expiry = parse_timestamp_secs("2027-05-01T00:00:00Z").unwrap();
    assert_eq!(parse_jetbrains_quota_xml(xml, after_license_expiry), None);
}

#[test]
fn junie_scanner_reads_stats_aggregate_and_summary_sessions() {
    let root = temp_dir("junie");
    let s1 = root.join("sessions").join("session-recent");
    let s2 = root.join("sessions").join("session-week");
    let s_old = root.join("sessions").join("session-old");
    fs::create_dir_all(&s1).unwrap();
    fs::create_dir_all(&s2).unwrap();
    fs::create_dir_all(&s_old).unwrap();

    let now = parse_timestamp_secs("2026-12-16T18:00:00Z").unwrap();
    let recent_ms = (now - 3_600) * 1_000;
    let week_ms = (now - 3 * 86_400) * 1_000;
    let old_ms = (now - 45 * 86_400) * 1_000;

    let agg = format!(
        r#"{{
            "formatVersion": 4,
            "updatedAt": {recent_ms},
            "eventsModifiedAt": {recent_ms},
            "stats": {{
                "prompts": 10,
                "byModel": [
                    {{
                        "model": "junie-lite/gpt-6-luna",
                        "calls": 120,
                        "cost": 0.0,
                        "inputTokens": 40000,
                        "cacheInputTokens": 600000,
                        "cacheCreateTokens": 50000,
                        "outputTokens": 10000
                    }}
                ]
            }}
        }}"#
    );
    fs::write(s1.join("stats-aggregate.json"), agg).unwrap();

    let summary = format!(
        r#"{{
            "sessionId": "session-week",
            "createdAt": {week_ms},
            "lastPromptAt": {week_ms},
            "mainAgent": {{
                "modelUsage": [
                    {{
                        "model": "claude-sonnet-4-6",
                        "cost": 1.25,
                        "inputTokens": 20000,
                        "cacheInputTokens": 100000,
                        "cacheCreateTokens": 10000,
                        "outputTokens": 5000
                    }}
                ]
            }}
        }}"#
    );
    fs::write(s2.join("summary.json"), summary).unwrap();

    let old_agg = format!(
        r#"{{"updatedAt":{old_ms},"eventsModifiedAt":{old_ms},"stats":{{"byModel":[{{"model":"gpt-5","calls":5,"inputTokens":99999,"outputTokens":99999}}]}}}}"#
    );
    fs::write(s_old.join("stats-aggregate.json"), old_agg).unwrap();

    let acc = scan_junie_dir(&root, now);
    assert_eq!(acc.source, Some(UsageSource::LocalLogs));
    assert_eq!(acc.sessions_30d, 2);
    assert_eq!(acc.window_5h.messages, 120);
    assert_eq!(acc.window_5h.total_tokens(), 700_000);
    assert_eq!(acc.window_7d.messages, 121);
    assert_eq!(acc.window_7d.total_tokens(), 835_000);
    assert_eq!(acc.window_30d.total_tokens(), 835_000);
    assert!(acc.window_30d.estimated_cost_usd > 1.25);

    let _ = fs::remove_dir_all(&root);
}
