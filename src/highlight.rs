use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Instant;

use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme as SyntaxTheme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;
use crate::review::{DiffLineKind, FileDiff, ReviewDetail};
use crate::term::color::Rgb;

const MAX_DIFF_HIGHLIGHT_FILE_LINES: usize = 2_000;
const MAX_DIFF_HIGHLIGHT_TOTAL_LINES: usize = 4_000;
const MAX_DIFF_HIGHLIGHT_LINE_BYTES: usize = 2_048;

/// Precomputed per-line syntax spans for a [`FileDiff`], indexed by the line
/// index in `FileDiff::lines`. Old (`Context`/`Remove`) and new (`Context`/`Add`)
/// sides are highlighted independently so multiline comments/strings opened on
/// one side never corrupt the other side.
#[derive(Clone, Debug, Default)]
pub struct FileDiffHighlight {
    pub old_spans: Vec<Vec<StyledSpan>>,
    pub new_spans: Vec<Vec<StyledSpan>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledSpan {
    pub range: Range<usize>,
    pub color: Rgb,
}

pub struct HighlightRequest {
    pub generation: u64,
    pub revision: u64,
    pub path: PathBuf,
    pub lines: Vec<String>,
}

/// Single process-wide syntect grammar & theme database shared by both the main
/// window and the Agent IDE window so we never load duplicate ~15-30 MB sets or
/// reload them when reopening the IDE window.
static SHARED_HIGHLIGHTER: OnceLock<Highlighter> = OnceLock::new();

pub(crate) fn shared_highlighter() -> &'static Highlighter {
    SHARED_HIGHLIGHTER.get_or_init(Highlighter::new)
}

/// Highlight all eligible files in `detail` within a bounded line budget.
/// Intended to run on background diff-loading threads (never on the UI thread).
pub fn highlight_review_detail(detail: &mut ReviewDetail) {
    let mut remaining = MAX_DIFF_HIGHLIGHT_TOTAL_LINES;
    let highlighter = shared_highlighter();
    for file in &mut detail.files {
        if remaining == 0 {
            break;
        }
        if file.binary || file.lines.is_empty() || file.lines.len() > MAX_DIFF_HIGHLIGHT_FILE_LINES
        {
            continue;
        }
        if file.lines.len() > remaining {
            continue;
        }
        if file
            .lines
            .iter()
            .any(|line| line.text.len() > MAX_DIFF_HIGHLIGHT_LINE_BYTES)
        {
            continue;
        }
        remaining = remaining.saturating_sub(file.lines.len());
        file.highlight = Some(highlighter.highlight_file_diff(file));
    }
}

/// Spawn the syntax highlighting worker. Keeping syntect off the UI thread is
/// what makes typing in large files stay smooth.
pub fn spawn_worker(proxy: EventLoopProxy<UserEvent>) -> Option<Sender<HighlightRequest>> {
    let (sender, receiver) = mpsc::channel::<HighlightRequest>();

    thread::Builder::new()
        .name("syntax-highlighter".into())
        .spawn(move || {
            while let Ok(mut request) = receiver.recv() {
                // While the UI was busy, several edits may have queued jobs.
                // Only the newest content matters.
                while let Ok(newer) = receiver.try_recv() {
                    request = newer;
                }

                let highlighter = shared_highlighter();
                let started = Instant::now();
                let spans = highlighter.highlight(&request.path, &request.lines);
                log::debug!(
                    "highlighted {} lines in {:?}",
                    request.lines.len(),
                    started.elapsed()
                );

                if proxy
                    .send_event(UserEvent::Highlight {
                        generation: request.generation,
                        revision: request.revision,
                        spans,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .ok()
        .map(|_| sender)
}

/// Request sent by `IdeWindow` to syntax-highlight an editor tab off the UI thread.
pub struct IdeHighlightRequest {
    pub path: PathBuf,
    pub revision: u64,
    pub lines: Vec<String>,
}

/// Spawn a dedicated syntax highlighting worker for `IdeWindow`.
/// Coalesces queued jobs per file path so opening multiple tabs never drops
/// another tab's initial highlight.
pub fn spawn_ide_worker(proxy: EventLoopProxy<UserEvent>) -> Option<Sender<IdeHighlightRequest>> {
    let (sender, receiver) = mpsc::channel::<IdeHighlightRequest>();

    thread::Builder::new()
        .name("ide-syntax-highlighter".into())
        .spawn(move || {
            let mut batch: Vec<IdeHighlightRequest> = Vec::new();

            while let Ok(first) = receiver.recv() {
                batch.clear();
                batch.push(first);
                while let Ok(newer) = receiver.try_recv() {
                    if let Some(existing) = batch.iter_mut().find(|req| req.path == newer.path) {
                        *existing = newer;
                    } else {
                        batch.push(newer);
                    }
                }
                let highlighter = shared_highlighter();
                for request in batch.drain(..) {
                    let spans = highlighter.highlight(&request.path, &request.lines);
                    if proxy
                        .send_event(UserEvent::IdeHighlight {
                            path: request.path,
                            revision: request.revision,
                            spans,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
        })
        .ok()
        .map(|_| sender)
}

/// TextMate grammars via syntect, the same family of grammars VS Code uses.
pub struct Highlighter {
    syntax_set: SyntaxSet,
    theme: SyntaxTheme,
}

impl Highlighter {
    pub fn new() -> Self {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        let theme_set = ThemeSet::load_defaults();
        let theme = [
            "base16-ocean.dark",
            "Solarized (dark)",
            "base16-eighties.dark",
        ]
        .iter()
        .find_map(|name| theme_set.themes.get(*name))
        .cloned()
        .or_else(|| theme_set.themes.values().next().cloned())
        .expect("syntect ships default themes");

        Self { syntax_set, theme }
    }

    /// Pick a grammar. JSX is highlighted with the JavaScript grammar, and
    /// TypeScript falls back to JavaScript because syntect's default set does
    /// not ship TS/TSX grammars.
    fn syntax_for(&self, path: &Path) -> &SyntaxReference {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| extension.to_ascii_lowercase());
        let extension = extension.as_deref().map(|extension| match extension {
            "jsx" | "mjs" | "cjs" | "ts" | "tsx" => "js",
            "jsonc" | "json5" => "json",
            // The default syntax set ships a Python grammar; map the common
            // variants explicitly so they always use it.
            "py" | "py3" | "pyw" | "pyi" => "py",
            other => other,
        });

        extension
            .and_then(|extension| self.syntax_set.find_syntax_by_extension(extension))
            .or_else(|| self.syntax_set.find_syntax_for_file(path).ok().flatten())
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text())
    }

    /// Return colored byte ranges per line. Lines must not include newlines.
    pub fn highlight(&self, path: &Path, lines: &[String]) -> Vec<Vec<StyledSpan>> {
        let syntax = self.syntax_for(path);

        let mut highlighter = HighlightLines::new(syntax, &self.theme);
        let mut result = Vec::with_capacity(lines.len());
        let mut terminated = String::new();

        for line in lines {
            // The default syntax set is loaded with `load_defaults_newlines`,
            // so grammars end line-scoped contexts (notably Python `#`
            // comments) on `\n`. Parsing a line without it leaves the comment
            // open and colors every following line as a comment.
            terminated.clear();
            terminated.push_str(line);
            terminated.push('\n');

            let Ok(ranges) = highlighter.highlight_line(&terminated, &self.syntax_set) else {
                result.push(Vec::new());
                continue;
            };

            let mut spans = Vec::with_capacity(ranges.len());
            let mut offset = 0;
            let line_len = line.len();
            for (style, text) in ranges {
                let start = offset;
                offset += text.len();
                // Drop the synthetic newline from the visible span ranges.
                let end = offset.min(line_len);
                if start >= end {
                    continue;
                }
                let color = style.foreground;
                spans.push(StyledSpan {
                    range: start..end,
                    color: Rgb {
                        r: color.r,
                        g: color.g,
                        b: color.b,
                    },
                });
            }
            result.push(spans);
        }

        result
    }

    /// Highlight old (`Context` + `Remove`) and new (`Context` + `Add`) lines
    /// of a diff independently, preserving byte offsets into `DiffLine::text`.
    pub fn highlight_file_diff(&self, file: &FileDiff) -> FileDiffHighlight {
        let len = file.lines.len();
        let mut old_spans = vec![Vec::new(); len];
        let mut new_spans = vec![Vec::new(); len];

        let mut old_indices = Vec::new();
        let mut old_lines = Vec::new();
        let mut new_indices = Vec::new();
        let mut new_lines = Vec::new();

        for (idx, line) in file.lines.iter().enumerate() {
            match line.kind {
                DiffLineKind::Context => {
                    old_indices.push(idx);
                    old_lines.push(line.text.clone());
                    new_indices.push(idx);
                    new_lines.push(line.text.clone());
                }
                DiffLineKind::Remove => {
                    old_indices.push(idx);
                    old_lines.push(line.text.clone());
                }
                DiffLineKind::Add => {
                    new_indices.push(idx);
                    new_lines.push(line.text.clone());
                }
                DiffLineKind::Hunk | DiffLineKind::Meta => {}
            }
        }

        if !old_lines.is_empty() {
            let old_path = Path::new(file.old_path.as_deref().unwrap_or(&file.path));
            let highlighted = self.highlight(old_path, &old_lines);
            for (idx, spans) in old_indices.into_iter().zip(highlighted) {
                old_spans[idx] = spans;
            }
        }

        if !new_lines.is_empty() {
            let new_path = Path::new(&file.path);
            let highlighted = self.highlight(new_path, &new_lines);
            for (idx, spans) in new_indices.into_iter().zip(highlighted) {
                new_spans[idx] = spans;
            }
        }

        FileDiffHighlight {
            old_spans,
            new_spans,
        }
    }
}

#[cfg(test)]
#[path = "tests/highlight.rs"]
mod tests;
