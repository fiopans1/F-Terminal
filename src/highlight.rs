use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Instant;

use syntect::highlighting::{
    HighlightIterator, HighlightState, Highlighter as SyntaxHighlighter, Theme as SyntaxTheme,
    ThemeSet,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};
use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;
use crate::term::color::Rgb;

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

/// Handle used by the UI to submit highlighting work and to abandon snapshots
/// that no longer match the editor contents.
#[derive(Clone)]
pub struct HighlightWorker {
    sender: Sender<HighlightRequest>,
    /// Latest generation the editor wants highlighted. The worker compares it
    /// against the job it is running and stops as soon as it becomes stale.
    latest: Arc<AtomicU64>,
}

impl HighlightWorker {
    pub fn send(&self, request: HighlightRequest) -> bool {
        self.latest.fetch_max(request.generation, Ordering::Relaxed);
        self.sender.send(request).is_ok()
    }

    /// Mark `generation` as the newest desired result. Any older in-flight job
    /// will abort at the next line instead of burning CPU on obsolete text.
    pub fn invalidate(&self, generation: u64) {
        self.latest.fetch_max(generation, Ordering::Relaxed);
    }
}

/// Spawn the syntax highlighting worker. Keeping syntect off the UI thread is
/// what makes typing in large files stay smooth.
pub fn spawn_worker(proxy: EventLoopProxy<UserEvent>) -> Option<HighlightWorker> {
    let (sender, receiver) = mpsc::channel::<HighlightRequest>();
    let latest = Arc::new(AtomicU64::new(0));
    let worker_latest = latest.clone();

    thread::Builder::new()
        .name("syntax-highlighter".into())
        .spawn(move || {
            let mut highlighter: Option<Highlighter> = None;

            while let Ok(mut request) = receiver.recv() {
                // While the UI was busy, several edits may have queued jobs.
                // Only the newest content matters.
                while let Ok(newer) = receiver.try_recv() {
                    request = newer;
                }

                let highlighter = highlighter.get_or_insert_with(Highlighter::new);
                let started = Instant::now();
                let generation = request.generation;
                let spans = highlighter.highlight_while(&request.path, &request.lines, || {
                    worker_latest.load(Ordering::Relaxed) == generation
                });
                let Some(spans) = spans else {
                    log::debug!(
                        "abandoned syntax highlighting for {} line(s)",
                        request.lines.len()
                    );
                    let _ = proxy.send_event(UserEvent::HighlightAborted { generation });
                    continue;
                };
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
        .map(|_| HighlightWorker { sender, latest })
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
            // The packdump ships a Python grammar, but map the variants
            // explicitly so Python keeps its colors on every platform.
            "py" | "py3" | "pyw" | "pyi" => "py",
            other => other,
        });

        extension
            .and_then(|extension| self.syntax_set.find_syntax_by_extension(extension))
            .or_else(|| self.syntax_set.find_syntax_for_file(path).ok().flatten())
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text())
    }

    /// Return colored byte ranges per line. Lines must not include newlines.
    #[cfg(test)]
    pub fn highlight(&self, path: &Path, lines: &[String]) -> Vec<Vec<StyledSpan>> {
        self.highlight_while(path, lines, || true)
            .expect("an uncancellable highlight always completes")
    }

    /// Highlight while `keep_going` returns true. Returning `None` means the
    /// caller's content became stale and the partial result should be dropped.
    fn highlight_while<F>(
        &self,
        path: &Path,
        lines: &[String],
        keep_going: F,
    ) -> Option<Vec<Vec<StyledSpan>>>
    where
        F: Fn() -> bool,
    {
        let syntax = self.syntax_for(path);
        let highlighter = SyntaxHighlighter::new(&self.theme);
        let mut parse_state = ParseState::new(syntax);
        let mut highlight_state = HighlightState::new(&highlighter, ScopeStack::new());
        let mut result = Vec::with_capacity(lines.len());
        let mut terminated = String::new();

        for line in lines {
            if !keep_going() {
                return None;
            }

            // `load_defaults_newlines` grammars terminate line contexts (such
            // as Python comments) with the trailing newline. Parsing a line
            // without it leaves the comment scope open and colors every
            // following line as a comment, so always feed a terminated line
            // and discard the synthetic byte from the span ranges.
            terminated.clear();
            terminated.push_str(line);
            terminated.push('\n');

            let Ok(ops) = parse_state.parse_line(&terminated, &self.syntax_set) else {
                result.push(Vec::new());
                continue;
            };

            let mut spans = Vec::new();
            let mut offset = 0;
            let line_len = line.len();
            for (style, text) in
                HighlightIterator::new(&mut highlight_state, &ops, &terminated, &highlighter)
            {
                let start = offset;
                offset += text.len();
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

        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_code() {
        let highlighter = Highlighter::new();
        let lines = vec!["fn main() {".to_owned(), "    let x = 1;".to_owned()];
        let spans = highlighter.highlight(Path::new("sample.rs"), &lines);

        assert_eq!(spans.len(), 2);
        assert!(!spans[0].is_empty());
        assert!(
            spans[0]
                .iter()
                .any(|span| span.color != Rgb { r: 0, g: 0, b: 0 })
        );
    }

    #[test]
    fn highlights_python_with_the_python_grammar() {
        let highlighter = Highlighter::new();
        for extension in ["py", "py3", "pyw", "pyi"] {
            let path = PathBuf::from(format!("sample.{extension}"));
            assert_eq!(
                highlighter.syntax_for(&path).name,
                "Python",
                "{extension} should use the Python grammar"
            );
        }

        let lines = vec![
            "def greet(name):".to_owned(),
            "    print(f\"Hello, {name}!\")".to_owned(),
        ];
        let spans = highlighter.highlight(Path::new("sample.py"), &lines);
        assert_eq!(
            spans[0].last().map(|span| span.range.end),
            Some(lines[0].len()),
            "highlighted spans should cover the whole line: {spans:?}"
        );

        let colors: std::collections::HashSet<_> = spans[0]
            .iter()
            .map(|span| (span.color.r, span.color.g, span.color.b))
            .collect();
        assert!(
            colors.len() > 1,
            "python keywords and identifiers should have different colors: {spans:?}"
        );
    }

    #[test]
    fn stale_highlight_jobs_can_be_abandoned() {
        let highlighter = Highlighter::new();
        let lines: Vec<String> = (0..200)
            .map(|index| format!("value_{index} = {index}"))
            .collect();

        let spans = highlighter.highlight_while(Path::new("sample.py"), &lines, || false);

        assert!(spans.is_none());
    }

    #[test]
    fn python_comments_do_not_bleed_into_following_lines() {
        let highlighter = Highlighter::new();
        let lines = vec!["value = 1  # a comment".to_owned(), "other = 2".to_owned()];
        let spans = highlighter.highlight(Path::new("sample.py"), &lines);

        let comment_start = lines[0].find('#').unwrap();
        let comment_color = spans[0]
            .iter()
            .find(|span| span.range.contains(&comment_start))
            .expect("comment span")
            .color;
        let next_line_colors: std::collections::HashSet<_> = spans[1]
            .iter()
            .map(|span| (span.color.r, span.color.g, span.color.b))
            .collect();

        assert!(
            next_line_colors.len() > 1
                && !next_line_colors.contains(&(comment_color.r, comment_color.g, comment_color.b)),
            "the comment should end at the newline: {spans:?}"
        );
    }

    #[test]
    fn highlights_multi_page_python_files() {
        let highlighter = Highlighter::new();
        let mut lines = Vec::new();
        for index in 0..300 {
            lines.push(format!("def function_{index}(value):"));
            lines.push(format!("    total = value * {index}"));
            lines.push("    return total".to_owned());
        }

        let spans = highlighter.highlight(Path::new("large.py"), &lines);

        assert_eq!(spans.len(), lines.len());
        assert!(spans.iter().all(|line| !line.is_empty()));
    }

    #[test]
    fn highlights_jsx_with_the_javascript_grammar() {
        let highlighter = Highlighter::new();
        let lines = vec![
            "const view = <div className=\"app\">{items.map((item) => item.name)}</div>;"
                .to_owned(),
        ];
        let javascript = highlighter.highlight(Path::new("sample.js"), &lines);

        for extension in ["jsx", "mjs", "cjs", "ts", "tsx"] {
            let path = PathBuf::from(format!("sample.{extension}"));
            assert_eq!(
                highlighter.highlight(&path, &lines),
                javascript,
                "{extension} should use the JavaScript grammar"
            );
        }
    }

    #[test]
    fn highlights_json_variants_as_json() {
        let highlighter = Highlighter::new();
        let lines = vec![r#"{"name": "f-terminal", "version": 1}"#.to_owned()];
        let json = highlighter.highlight(Path::new("sample.json"), &lines);

        for extension in ["jsonc", "json5"] {
            let path = PathBuf::from(format!("sample.{extension}"));
            assert_eq!(highlighter.highlight(&path, &lines), json);
        }
    }
}
