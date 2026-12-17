//! Cross-platform OS desktop notifications with rate-limiting, deduplication,
//! text sanitization, and non-blocking background dispatch.
//!
//! Uses built-in OS tools via [`crate::process::command`] so F-Terminal stays
//! zero-dependency and never flashes a console window on Windows.

use std::collections::HashMap;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::NotificationsConfig;
use crate::workspace::PaneId;

const MAX_TITLE_CHARS: usize = 100;
const MAX_BODY_CHARS: usize = 240;
const CHANNEL_CAPACITY: usize = 8;
const CHILD_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(50);
const GLOBAL_BURST_SPACING: Duration = Duration::from_millis(400);
const CROSS_CHANNEL_DEDUPE_WINDOW: Duration = Duration::from_secs(2);
const MAX_TRACKED_PANES: usize = 256;

#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_AUMID: &str = "com.fiopans1.f-terminal";
#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_POWERSHELL_FALLBACK_AUMID: &str =
    r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe";

#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_TOAST_SCRIPT: &str = concat!(
    "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; ",
    "[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null; ",
    "$xml = New-Object Windows.Data.Xml.Dom.XmlDocument; ",
    "$xml.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text/><text/></binding></visual></toast>'); ",
    "$nodes = $xml.GetElementsByTagName('text'); ",
    "$null = $nodes.Item(0).AppendChild($xml.CreateTextNode($env:F_TERM_NOTIFY_TITLE)); ",
    "$null = $nodes.Item(1).AppendChild($xml.CreateTextNode($env:F_TERM_NOTIFY_BODY)); ",
    "if ($env:F_TERM_NOTIFY_SILENT -eq '1') { ",
    "$audio = $xml.CreateElement('audio'); ",
    "$audio.SetAttribute('silent', 'true'); ",
    "$null = $xml.DocumentElement.AppendChild($audio); ",
    "}; ",
    "$toast = [Windows.UI.Notifications.ToastNotification]::new($xml); ",
    "[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($env:F_TERM_NOTIFY_APP_ID).Show($toast)"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyUrgency {
    Normal,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyChannel {
    AgentBlocked,
    AgentAttention,
    AgentDone,
    AgentError,
    Osc,
    Bell,
}

impl NotifyChannel {
    pub fn is_agent(self) -> bool {
        matches!(
            self,
            Self::AgentBlocked | Self::AgentAttention | Self::AgentDone | Self::AgentError
        )
    }

    pub fn enabled_in(self, config: &NotificationsConfig) -> bool {
        if !config.enabled {
            return false;
        }
        match self {
            Self::AgentBlocked | Self::AgentAttention => config.on_agent_attention,
            Self::AgentDone => config.on_agent_done,
            Self::AgentError => config.on_agent_error,
            Self::Osc => config.on_osc,
            Self::Bell => config.on_bell,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationEvent {
    pub pane: PaneId,
    pub channel: NotifyChannel,
    pub urgency: NotifyUrgency,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Copy, Debug)]
struct PaneRecord {
    last_sent: Instant,
    last_urgency: NotifyUrgency,
    last_agent_sent: Option<Instant>,
}

/// Rate-limits and cross-channel deduplicates desktop notifications per pane
/// and globally so runaway `BEL`/OSC loops or duplicate OSC 7501 + OSC 9
/// bursts never flood the OS.
#[derive(Default)]
pub struct NotifyLimiter {
    panes: HashMap<PaneId, PaneRecord>,
    last_global: Option<(Instant, NotifyUrgency)>,
}

impl NotifyLimiter {
    pub fn should_dispatch(
        &mut self,
        event: &NotificationEvent,
        config: &NotificationsConfig,
        now: Instant,
    ) -> bool {
        if !event.channel.enabled_in(config) {
            return false;
        }

        if let Some(record) = self.panes.get(&event.pane) {
            // Agents frequently emit OSC 7501 state=done alongside OSC 9 or BEL.
            if !event.channel.is_agent()
                && record.last_agent_sent.is_some_and(|at| {
                    now.saturating_duration_since(at) < CROSS_CHANNEL_DEDUPE_WINDOW
                })
            {
                return false;
            }

            let cooldown = Duration::from_millis(config.cooldown_ms);
            let elapsed = now.saturating_duration_since(record.last_sent);
            let preempts = event.urgency == NotifyUrgency::Critical
                && record.last_urgency == NotifyUrgency::Normal;
            if elapsed < cooldown && !preempts {
                return false;
            }
        }

        if let Some((global_at, global_urgency)) = self.last_global {
            let elapsed = now.saturating_duration_since(global_at);
            let preempts =
                event.urgency == NotifyUrgency::Critical && global_urgency == NotifyUrgency::Normal;
            if elapsed < GLOBAL_BURST_SPACING && !preempts {
                return false;
            }
        }

        if self.panes.len() >= MAX_TRACKED_PANES && !self.panes.contains_key(&event.pane) {
            let cutoff = Duration::from_millis(config.cooldown_ms.max(10_000));
            self.panes
                .retain(|_, record| now.saturating_duration_since(record.last_sent) < cutoff);
            if self.panes.len() >= MAX_TRACKED_PANES
                && let Some(oldest) = self
                    .panes
                    .iter()
                    .min_by_key(|(_, record)| record.last_sent)
                    .map(|(pane, _)| *pane)
            {
                self.panes.remove(&oldest);
            }
        }

        let prev_agent = self
            .panes
            .get(&event.pane)
            .and_then(|record| record.last_agent_sent);
        self.panes.insert(
            event.pane,
            PaneRecord {
                last_sent: now,
                last_urgency: event.urgency,
                last_agent_sent: if event.channel.is_agent() {
                    Some(now)
                } else {
                    prev_agent
                },
            },
        );
        self.last_global = Some((now, event.urgency));
        true
    }
}

#[derive(Clone, Debug)]
struct DispatchPayload {
    title: String,
    body: String,
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    urgency: NotifyUrgency,
    #[cfg_attr(all(unix, not(target_os = "macos")), allow(dead_code))]
    sound: bool,
}

/// Non-blocking OS notification dispatcher backed by a single bounded worker
/// thread spawned lazily on first notification.
#[derive(Default)]
pub struct OsNotifier {
    tx: Option<SyncSender<DispatchPayload>>,
}

impl OsNotifier {
    pub fn send(&mut self, event: &NotificationEvent, sound: bool) {
        let title = sanitize_text(&event.title, MAX_TITLE_CHARS);
        let title = if title.is_empty() {
            "F-Terminal".to_owned()
        } else {
            title
        };
        let body = sanitize_text(&event.body, MAX_BODY_CHARS);
        let payload = DispatchPayload {
            title,
            body,
            urgency: event.urgency,
            sound,
        };

        let tx = self.tx.get_or_insert_with(spawn_worker);
        if tx.try_send(payload).is_err() {
            log::debug!("OS notification queue full or closed; dropping notification");
        }
    }
}

fn spawn_worker() -> SyncSender<DispatchPayload> {
    let (tx, rx) = mpsc::sync_channel::<DispatchPayload>(CHANNEL_CAPACITY);
    let _ = thread::Builder::new()
        .name("os-notifier".into())
        .spawn(move || {
            while let Ok(payload) = rx.recv() {
                dispatch_platform(&payload);
            }
        });
    tx
}

/// Strip NUL, control characters, and Unicode BiDi controls, collapse
/// whitespace into single spaces, and clamp to `max_chars`.
pub fn sanitize_text(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut cleaned = String::with_capacity(input.len().min(max_chars));
    let mut pending_space = false;
    let mut count = 0usize;
    let mut truncated = false;

    for ch in input.chars() {
        if ch == '\0' || is_bidi_control(ch) {
            continue;
        }
        if ch.is_whitespace() || ch.is_control() {
            if !cleaned.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count >= max_chars {
                truncated = true;
                break;
            }
            cleaned.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max_chars {
            truncated = true;
            break;
        }
        cleaned.push(ch);
        count += 1;
    }

    if truncated {
        cleaned.pop();
        cleaned.push('…');
    }
    cleaned
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{061c}'
    )
}

/// Escape Pango/XML metacharacters for `notify-send` body text.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn escape_xml_text(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Injection-safe `osascript` arguments using `on run argv` and `--`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn macos_osascript_args(title: &str, body: &str, sound: bool) -> Vec<String> {
    let notify_line = if sound {
        "display notification (item 2 of argv) with title (item 1 of argv) sound name \"default\""
    } else {
        "display notification (item 2 of argv) with title (item 1 of argv)"
    };
    vec![
        "-e".to_owned(),
        "on run argv".to_owned(),
        "-e".to_owned(),
        notify_line.to_owned(),
        "-e".to_owned(),
        "end run".to_owned(),
        "--".to_owned(),
        title.to_owned(),
        body.to_owned(),
    ]
}

/// Injection-safe `notify-send` arguments with `--` and XML-escaped body.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn linux_notify_send_args(title: &str, body: &str, urgency: NotifyUrgency) -> Vec<String> {
    let urgency_arg = match urgency {
        NotifyUrgency::Normal => "--urgency=normal",
        NotifyUrgency::Critical => "--urgency=critical",
    };
    vec![
        "--app-name=F-Terminal".to_owned(),
        "--icon=f-terminal".to_owned(),
        "--hint=string:desktop-entry:f-terminal".to_owned(),
        urgency_arg.to_owned(),
        "--".to_owned(),
        title.to_owned(),
        escape_xml_text(body),
    ]
}

/// Static Windows PowerShell 5.1 command arguments and env vars for WinRT Toast.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_toast_spec(
    title: &str,
    body: &str,
    sound: bool,
    app_id: &str,
) -> (Vec<&'static str>, Vec<(&'static str, String)>) {
    let args = vec![
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        WINDOWS_TOAST_SCRIPT,
    ];
    let env = vec![
        ("F_TERM_NOTIFY_TITLE", title.to_owned()),
        ("F_TERM_NOTIFY_BODY", body.to_owned()),
        ("F_TERM_NOTIFY_APP_ID", app_id.to_owned()),
        (
            "F_TERM_NOTIFY_SILENT",
            if sound { "0" } else { "1" }.to_owned(),
        ),
    ];
    (args, env)
}

#[cfg(windows)]
fn resolve_windows_powershell() -> PathBuf {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate = PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("powershell.exe")
}

#[cfg(windows)]
fn resolve_windows_app_id() -> &'static str {
    let has_shortcut = [
        std::env::var_os("ProgramData").map(|p| {
            PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs\F-Terminal.lnk")
        }),
        std::env::var_os("APPDATA").map(|p| {
            PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs\F-Terminal.lnk")
        }),
    ]
    .into_iter()
    .flatten()
    .any(|path| path.is_file());

    if has_shortcut {
        WINDOWS_AUMID
    } else {
        WINDOWS_POWERSHELL_FALLBACK_AUMID
    }
}

fn dispatch_platform(payload: &DispatchPayload) {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = crate::process::command("/usr/bin/osascript");
        cmd.args(macos_osascript_args(
            &payload.title,
            &payload.body,
            payload.sound,
        ));
        run_bounded(cmd, "osascript");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut cmd = crate::process::command("notify-send");
        cmd.args(linux_notify_send_args(
            &payload.title,
            &payload.body,
            payload.urgency,
        ));
        run_bounded(cmd, "notify-send");
    }

    #[cfg(windows)]
    {
        let (args, envs) = windows_toast_spec(
            &payload.title,
            &payload.body,
            payload.sound,
            resolve_windows_app_id(),
        );
        let mut cmd = crate::process::command(resolve_windows_powershell());
        cmd.args(args);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        run_bounded(cmd, "powershell toast");
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = payload;
    }
}

fn run_bounded(mut cmd: Command, label: &str) {
    static MISSING_LOGGED: AtomicBool = AtomicBool::new(false);

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            if error.kind() == std::io::ErrorKind::NotFound {
                if !MISSING_LOGGED.swap(true, Ordering::Relaxed) {
                    log::info!("OS notifier `{label}` is not available: {error}");
                }
            } else {
                log::warn!("failed to spawn OS notifier `{label}`: {error}");
            }
            return;
        }
    };

    reap_with_timeout(&mut child, label);
}

fn reap_with_timeout(child: &mut Child, label: &str) {
    let deadline = Instant::now() + CHILD_WAIT_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    log::warn!("OS notifier `{label}` timed out; killing child");
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                thread::sleep(CHILD_POLL_INTERVAL);
            }
            Err(error) => {
                log::warn!("error waiting for OS notifier `{label}`: {error}");
                return;
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/notify.rs"]
mod tests;
