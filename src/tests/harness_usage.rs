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
    // 2026-01-01T00:00:00Z == 1767225600
    assert_eq!(
        parse_timestamp_secs("2026-01-01T00:00:00Z"),
        Some(1_767_225_600)
    );
    // Fractional seconds & positive offset (+02:00 subtracts 7200s to get UTC)
    assert_eq!(
        parse_timestamp_secs("2026-01-01T02:00:00.512+02:00"),
        Some(1_767_225_600)
    );
    // Negative offset (-05:00 adds 18000s to get UTC)
    assert_eq!(
        parse_timestamp_secs("2025-12-31T19:00:00-05:00"),
        Some(1_767_225_600)
    );
    // Leap day 2024-02-29T12:00:00Z == 1709208000
    assert_eq!(
        parse_timestamp_secs("2024-02-29T12:00:00Z"),
        Some(1_709_208_000)
    );
    // Date-only
    assert_eq!(parse_timestamp_secs("2026-01-01"), Some(1_767_225_600));
    // Unix seconds and milliseconds
    assert_eq!(parse_timestamp_secs("1767225600"), Some(1_767_225_600));
    assert_eq!(parse_timestamp_secs("1767225600123"), Some(1_767_225_600));
    // Invalid strings
    assert_eq!(parse_timestamp_secs(""), None);
    assert_eq!(parse_timestamp_secs("not-a-timestamp"), None);
}

#[test]
fn claude_scanner_deduplicates_message_ids_and_buckets_windows() {
    let root = temp_dir("claude");
    let proj = root.join("projects").join("demo-repo");
    fs::create_dir_all(&proj).unwrap();

    // Reference "now": 2026-06-15T12:00:00Z
    let now = parse_timestamp_secs("2026-06-15T12:00:00Z").unwrap();
    // 1h ago (in 5h, 7d, 30d), duplicate message.id with progressive output_tokens (50 then 400)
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

    // 5h window: only msg_01 (deduped to output=400, NOT 450!)
    assert_eq!(acc.window_5h.messages, 1);
    assert_eq!(acc.window_5h.input, 1_000);
    assert_eq!(acc.window_5h.output, 400);
    assert_eq!(acc.window_5h.cache_read, 9_000);
    // Cache hit ratio for msg_01: 9000 / (1000 + 9000) = 0.9
    let hit = acc.window_5h.cache_hit_ratio().unwrap();
    assert!((hit - 0.9).abs() < 0.001);

    // 7d window: msg_01 + msg_02
    assert_eq!(acc.window_7d.messages, 2);
    assert_eq!(acc.window_7d.input, 3_000);
    assert_eq!(acc.window_7d.output, 900);
    assert_eq!(acc.window_7d.cache_write, 1_000);

    // 30d window: msg_01 + msg_02 + msg_03 (msg_old > 30d excluded)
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
    let reset_5h = now + 7_200; // resets in 2h
    let reset_7d = now + 259_200; // resets in 3d

    let line0 = r#"{"type":"turn_context","timestamp":"2026-06-15T11:30:00Z","payload":{"model":"gpt-5-codex"}}"#;
    let line1 = format!(
        r#"{{"type":"event_msg","timestamp":"2026-06-15T11:31:00Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":500}},"last_token_usage":{{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":500}}}},"rate_limits":{{"plan_type":"plus","primary":{{"used_percent":25,"window_minutes":300,"resets_at":{reset_5h}}},"secondary":{{"used_percent":40,"window_minutes":10080,"resets_at":{reset_7d}}}}}}}}}"#
    );
    // Duplicate total_token_usage emission with updated rate_limits — tokens MUST NOT double count!
    let line2 = format!(
        r#"{{"type":"event_msg","timestamp":"2026-06-15T11:31:05Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":500}},"last_token_usage":{{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":500}}}},"rate_limits":{{"plan_type":"plus","primary":{{"used_percent":27,"window_minutes":300,"resets_at":{reset_5h}}},"secondary":{{"used_percent":41,"window_minutes":10080,"resets_at":{reset_7d}}}}}}}}}"#
    );
    // Second turn: cumulative increases by (+5000 input, +3000 cached, +1000 output, +200 reasoning)
    let line3 = format!(
        r#"{{"type":"event_msg","timestamp":"2026-06-15T11:45:00Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":15000,"cached_input_tokens":11000,"output_tokens":2500,"reasoning_output_tokens":700}}}},"rate_limits":{{"plan_type":"plus","primary":{{"used_percent":42,"window_minutes":300,"resets_at":{reset_5h}}},"secondary":{{"used_percent":55,"window_minutes":10080,"resets_at":{reset_7d}}}}}}}}}"#
    );
    let jsonl = format!("{line0}\n{line1}\n{line2}\n{line3}\n");
    fs::write(sess.join("rollout-001.jsonl"), jsonl).unwrap();

    let acc = scan_codex_dir(&root, now);
    assert_eq!(acc.sessions_30d, 1);
    // Total across 2 distinct turns:
    // raw input=15000, cached=11000 -> uncached input=4000, cache_read=11000
    // raw output=2500, reasoning=700 -> visible output=1800, reasoning=700
    assert_eq!(acc.window_5h.messages, 2);
    assert_eq!(acc.window_5h.input, 4_000);
    assert_eq!(acc.window_5h.cache_read, 11_000);
    assert_eq!(acc.window_5h.output, 1_800);
    assert_eq!(acc.window_5h.reasoning, 700);
    assert_eq!(acc.window_5h.total_tokens(), 17_500);

    let live = acc.live_quota.as_ref().expect("live quota parsed");
    assert_eq!(live.plan.as_deref(), Some("ChatGPT Plus"));
    let p = live.primary.as_ref().unwrap();
    assert!((p.used_percent - 42.0).abs() < 0.01);
    assert_eq!(p.resets_at_unix, Some(reset_5h));
    assert!(p.live);
    let s = live.secondary.as_ref().unwrap();
    assert!((s.used_percent - 55.0).abs() < 0.01);
    assert_eq!(s.label, "7d weekly");

    // Check expired window resets to 0%
    let after_reset = scan_codex_dir(&root, reset_5h + 60);
    let expired_p = after_reset.live_quota.unwrap().primary.unwrap();
    assert_eq!(expired_p.used_percent, 0.0);
    assert_eq!(expired_p.resets_at_unix, None);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn opencode_scanner_parses_assistant_messages_and_exact_cost() {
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

    let acc = scan_opencode_dirs(std::slice::from_ref(&root), now);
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
    // uncached_input = (12000 - 7000) + 500 = 5500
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
    let p = h.primary_quota.as_ref().unwrap();
    assert!(!p.live);
    assert!((p.used_percent - 50.0).abs() < 0.01);
    let s = h.secondary_quota.as_ref().unwrap();
    assert!((s.used_percent - 10.0).abs() < 0.01);
    let b = h.budget_quota.as_ref().unwrap();
    assert!((b.used_percent - 20.0).abs() < 0.01);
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
