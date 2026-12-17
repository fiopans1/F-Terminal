use super::*;

fn event(pane: u64, channel: NotifyChannel, urgency: NotifyUrgency) -> NotificationEvent {
    NotificationEvent {
        pane: PaneId(pane),
        channel,
        urgency,
        title: "Title".to_owned(),
        body: "Body".to_owned(),
    }
}

#[test]
fn sanitize_strips_controls_bidi_and_collapses_whitespace() {
    let raw = "Hello\x00\x07\r\n\t  \u{202e}World\u{2066}   test\n";
    assert_eq!(sanitize_text(raw, 100), "Hello World test");
}

#[test]
fn sanitize_clamps_long_text_with_ellipsis() {
    let long = "abcdefghij";
    assert_eq!(sanitize_text(long, 6), "abcde…");
    assert_eq!(sanitize_text("short", 10), "short");
    assert_eq!(sanitize_text("exact", 5), "exact");
}

#[test]
fn escape_xml_text_escapes_pango_metacharacters() {
    assert_eq!(
        escape_xml_text("Vec<String> & <b>tag</b>"),
        "Vec&lt;String&gt; &amp; &lt;b&gt;tag&lt;/b&gt;"
    );
}

#[test]
fn macos_args_pass_untrusted_text_via_argv_after_separator() {
    let args = macos_osascript_args("Title \"quoted\"", "Body 'quoted' \\", true);
    assert_eq!(args[0], "-e");
    assert_eq!(args[1], "on run argv");
    assert!(args[3].contains("sound name \"default\""));
    assert_eq!(args[6], "--");
    assert_eq!(args[7], "Title \"quoted\"");
    assert_eq!(args[8], "Body 'quoted' \\");

    let silent = macos_osascript_args("T", "B", false);
    assert!(!silent[3].contains("sound name"));
}

#[test]
fn linux_args_include_separator_urgency_and_escaped_body() {
    let args = linux_notify_send_args("-evil", "a < b & c > d", NotifyUrgency::Critical);
    assert!(args.contains(&"--urgency=critical".to_owned()));
    let sep = args.iter().position(|arg| arg == "--").unwrap();
    assert_eq!(args[sep + 1], "-evil");
    assert_eq!(args[sep + 2], "a &lt; b &amp; c &gt; d");
}

#[test]
fn windows_toast_spec_uses_static_script_and_env_vars() {
    let (args, envs) = windows_toast_spec("T <1>", "B & '2'", false, WINDOWS_AUMID);
    assert!(args.contains(&"-NoProfile"));
    assert!(args.contains(&"-NonInteractive"));
    assert_eq!(envs.len(), 4);
    assert_eq!(envs[0], ("F_TERM_NOTIFY_TITLE", "T <1>".to_owned()));
    assert_eq!(envs[1], ("F_TERM_NOTIFY_BODY", "B & '2'".to_owned()));
    assert_eq!(envs[2], ("F_TERM_NOTIFY_APP_ID", WINDOWS_AUMID.to_owned()));
    assert_eq!(envs[3], ("F_TERM_NOTIFY_SILENT", "1".to_owned()));
}

#[test]
fn limiter_enforces_channel_toggles_and_cooldown() {
    let mut limiter = NotifyLimiter::default();
    let cfg = NotificationsConfig::default();
    let t0 = Instant::now();

    // Bell is off by default.
    assert!(!limiter.should_dispatch(
        &event(1, NotifyChannel::Bell, NotifyUrgency::Normal),
        &cfg,
        t0
    ));

    // Agent done allowed initially, blocked within cooldown, allowed after.
    let done = event(1, NotifyChannel::AgentDone, NotifyUrgency::Normal);
    assert!(limiter.should_dispatch(&done, &cfg, t0));
    assert!(!limiter.should_dispatch(&done, &cfg, t0 + Duration::from_secs(1)));
    assert!(limiter.should_dispatch(&done, &cfg, t0 + Duration::from_secs(4)));
}

#[test]
fn limiter_allows_critical_preemption_and_dedupes_cross_channel() {
    let mut limiter = NotifyLimiter::default();
    let cfg = NotificationsConfig {
        on_bell: true,
        ..NotificationsConfig::default()
    };
    let t0 = Instant::now();

    // Normal bell accepted on pane 1.
    assert!(limiter.should_dispatch(
        &event(1, NotifyChannel::Bell, NotifyUrgency::Normal),
        &cfg,
        t0
    ));
    // Critical permission request preempts the bell cooldown immediately.
    assert!(limiter.should_dispatch(
        &event(1, NotifyChannel::AgentBlocked, NotifyUrgency::Critical),
        &cfg,
        t0 + Duration::from_millis(100),
    ));
    // Immediately following OSC 9 on the same pane is deduped against AgentBlocked.
    assert!(!limiter.should_dispatch(
        &event(1, NotifyChannel::Osc, NotifyUrgency::Normal),
        &cfg,
        t0 + Duration::from_millis(500),
    ));
    // After both dedupe & cooldown, OSC 9 works again.
    assert!(limiter.should_dispatch(
        &event(1, NotifyChannel::Osc, NotifyUrgency::Normal),
        &cfg,
        t0 + Duration::from_secs(4),
    ));
}

#[test]
fn limiter_enforces_global_burst_spacing_across_panes() {
    let mut limiter = NotifyLimiter::default();
    let cfg = NotificationsConfig::default();
    let t0 = Instant::now();

    assert!(limiter.should_dispatch(
        &event(1, NotifyChannel::Osc, NotifyUrgency::Normal),
        &cfg,
        t0
    ));
    assert!(!limiter.should_dispatch(
        &event(2, NotifyChannel::Osc, NotifyUrgency::Normal),
        &cfg,
        t0 + Duration::from_millis(100),
    ));
    assert!(limiter.should_dispatch(
        &event(2, NotifyChannel::Osc, NotifyUrgency::Normal),
        &cfg,
        t0 + Duration::from_millis(500),
    ));
}
