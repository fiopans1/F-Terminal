use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Instant;

use syntect::easy::HighlightLines;
use syntect::highlighting::{
    Color as SynColor, FontStyle, ScopeSelectors, StyleModifier, Theme as SyntaxTheme, ThemeItem,
    ThemeSettings,
};
use syntect::parsing::{SyntaxDefinition, SyntaxReference, SyntaxSet};
use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;
use crate::highlight_grammars::EXTRA_GRAMMARS;
use crate::review::{DiffLineKind, FileDiff, ReviewDetail};
use crate::term::color::{Rgb, Theme};

const MAX_DIFF_HIGHLIGHT_FILE_LINES: usize = 3_000;
const MAX_DIFF_HIGHLIGHT_TOTAL_LINES: usize = 6_000;
const MAX_DIFF_HIGHLIGHT_LINE_BYTES: usize = 4_096;
/// Individual lines longer than this (typically minified bundles) are skipped
/// during highlighting without aborting syntax coloring for the rest of the file.
const MAX_SINGLE_LINE_BYTES: usize = 8_192;
/// Maximum lines highlighted per file so huge logs/dumps stay snappy.
pub const MAX_HIGHLIGHT_LINES: usize = 40_000;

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
    pub theme: Theme,
}

/// Single process-wide syntect grammar & dynamic-theme database shared by every
/// window so we never load duplicate grammar sets or reload them when reopening
/// secondary windows.
static SHARED_HIGHLIGHTER: OnceLock<Highlighter> = OnceLock::new();

pub(crate) fn shared_highlighter() -> &'static Highlighter {
    SHARED_HIGHLIGHTER.get_or_init(Highlighter::new)
}

/// Human-friendly language label for `path` using the process-wide grammar set.
pub fn language_name(path: &Path) -> &'static str {
    shared_highlighter().language_name(path)
}

/// Highlight all eligible files in `detail` within a bounded line budget using
/// the default Foundry palette.
pub fn highlight_review_detail(detail: &mut ReviewDetail) {
    highlight_review_detail_with_theme(detail, &Theme::foundry());
}

/// Highlight all eligible files in `detail` within a bounded line budget using
/// `theme` so diff syntax colors harmonize with the active F-Terminal theme.
pub fn highlight_review_detail_with_theme(detail: &mut ReviewDetail, theme: &Theme) {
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
        file.highlight = Some(highlighter.highlight_file_diff_with_theme(file, theme));
    }
}

/// Spawn the syntax highlighting worker for the main window.
pub fn spawn_worker(proxy: EventLoopProxy<UserEvent>) -> Option<Sender<HighlightRequest>> {
    let (sender, receiver) = mpsc::channel::<HighlightRequest>();

    thread::Builder::new()
        .name("syntax-highlighter".into())
        .spawn(move || {
            while let Ok(mut request) = receiver.recv() {
                while let Ok(newer) = receiver.try_recv() {
                    request = newer;
                }

                let highlighter = shared_highlighter();
                let started = Instant::now();
                let spans =
                    highlighter.highlight_with_theme(&request.path, &request.lines, &request.theme);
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
    pub theme: Theme,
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
                    let spans = highlighter.highlight_with_theme(
                        &request.path,
                        &request.lines,
                        &request.theme,
                    );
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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ThemeKey {
    bg: (u8, u8, u8),
    fg: (u8, u8, u8),
    accent: (u8, u8, u8),
    dim: (u8, u8, u8),
    ansi1: (u8, u8, u8),
    ansi2: (u8, u8, u8),
    ansi3: (u8, u8, u8),
    ansi4: (u8, u8, u8),
    ansi5: (u8, u8, u8),
    ansi6: (u8, u8, u8),
}

impl ThemeKey {
    fn from_theme(theme: &Theme) -> Self {
        let rgb = |c: Rgb| (c.r, c.g, c.b);
        Self {
            bg: rgb(theme.background),
            fg: rgb(theme.foreground),
            accent: rgb(theme.accent),
            dim: rgb(theme.sidebar_text_dim),
            ansi1: rgb(theme.ansi[1]),
            ansi2: rgb(theme.ansi[2]),
            ansi3: rgb(theme.ansi[3]),
            ansi4: rgb(theme.ansi[4]),
            ansi5: rgb(theme.ansi[5]),
            ansi6: rgb(theme.ansi[6]),
        }
    }
}

/// TextMate/Sublime grammars via syntect extended with modern languages and
/// dynamic theme-aware coloring derived from F-Terminal's active `Theme`.
pub struct Highlighter {
    syntax_set: SyntaxSet,
    theme_cache: Mutex<HashMap<ThemeKey, SyntaxTheme>>,
}

impl Highlighter {
    pub fn new() -> Self {
        let mut builder = SyntaxSet::load_defaults_newlines().into_builder();
        for &(label, yaml) in EXTRA_GRAMMARS {
            match SyntaxDefinition::load_from_str(yaml, true, None) {
                Ok(def) => builder.add(def),
                Err(error) => log::warn!("failed to load bundled grammar {label}: {error}"),
            }
        }
        let syntax_set = builder.build();

        Self {
            syntax_set,
            theme_cache: Mutex::new(HashMap::new()),
        }
    }

    fn syntax_theme_for(&self, theme: &Theme) -> SyntaxTheme {
        let key = ThemeKey::from_theme(theme);
        if let Ok(guard) = self.theme_cache.lock()
            && let Some(cached) = guard.get(&key)
        {
            return cached.clone();
        }
        let built = build_syntax_theme(theme);
        if let Ok(mut guard) = self.theme_cache.lock() {
            if guard.len() > 16 {
                guard.clear();
            }
            guard.insert(key, built.clone());
        }
        built
    }

    /// Human-readable detected language name for status bar display.
    pub fn language_name(&self, path: &Path) -> &str {
        self.syntax_for(path).name.as_str()
    }

    /// Pick a grammar by filename and extension, preferring our modern bundled
    /// definitions over legacy fallbacks.
    pub(crate) fn syntax_for(&self, path: &Path) -> &SyntaxReference {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            let lower = name.to_ascii_lowercase();
            let special_ext = if lower == "dockerfile"
                || lower == "containerfile"
                || lower.starts_with("dockerfile.")
                || lower.starts_with("containerfile.")
            {
                Some("dockerfile")
            } else if lower == "cmakelists.txt" {
                Some("cmake")
            } else if lower == "justfile" || lower == ".justfile" {
                Some("just")
            } else if lower == "cargo.lock" || lower == "poetry.lock" {
                Some("toml")
            } else if lower == ".editorconfig"
                || lower == ".env"
                || lower.starts_with(".env.")
                || lower == ".gitignore"
                || lower == ".dockerignore"
            {
                Some("ini")
            } else if lower == "makefile" || lower == "gnumakefile" {
                Some("mk")
            } else {
                None
            };
            if let Some(ext) = special_ext
                && let Some(syntax) = self.syntax_set.find_syntax_by_extension(ext)
            {
                return syntax;
            }
        }

        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| extension.to_ascii_lowercase());
        let mapped = extension.as_deref().map(|extension| match extension {
            "mjs" | "cjs" => "js",
            "ts" | "mts" | "cts" => "ts",
            "tsx" | "jsx" => "tsx",
            "jsonc" | "json5" => "json",
            "py" | "py3" | "pyw" | "pyi" => "py",
            "yml" => "yaml",
            "h" | "hpp" | "hxx" | "cc" | "cxx" => "cpp",
            "bash" | "zsh" => "sh",
            other => other,
        });

        mapped
            .and_then(|extension| self.syntax_set.find_syntax_by_extension(extension))
            .or_else(|| self.syntax_set.find_syntax_for_file(path).ok().flatten())
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text())
    }

    /// Return colored byte ranges per line using the default Foundry theme.
    #[cfg(test)]
    pub fn highlight(&self, path: &Path, lines: &[String]) -> Vec<Vec<StyledSpan>> {
        self.highlight_with_theme(path, lines, &Theme::foundry())
    }

    /// Return colored byte ranges per line adapted to `theme`.
    pub fn highlight_with_theme(
        &self,
        path: &Path,
        lines: &[String],
        theme: &Theme,
    ) -> Vec<Vec<StyledSpan>> {
        let syntax = self.syntax_for(path);
        let syntax_theme = self.syntax_theme_for(theme);
        self.highlight_with_syntax(syntax, &syntax_theme, lines)
    }

    /// Highlight a fenced code snippet using a Markdown language tag (e.g. `"rs"`, `"ts"`, `"toml"`).
    pub fn highlight_code_block(
        &self,
        lang: &str,
        lines: &[String],
        theme: &Theme,
    ) -> Vec<Vec<StyledSpan>> {
        let token = lang.trim().to_ascii_lowercase();
        let syntax = if token.is_empty() {
            self.syntax_set.find_syntax_plain_text()
        } else {
            let fake_path = PathBuf::from(format!("snippet.{token}"));
            self.syntax_set
                .find_syntax_by_token(&token)
                .unwrap_or_else(|| self.syntax_for(&fake_path))
        };
        let syntax_theme = self.syntax_theme_for(theme);
        self.highlight_with_syntax(syntax, &syntax_theme, lines)
    }

    fn highlight_with_syntax(
        &self,
        syntax: &SyntaxReference,
        syntax_theme: &SyntaxTheme,
        lines: &[String],
    ) -> Vec<Vec<StyledSpan>> {
        let mut highlighter = HighlightLines::new(syntax, syntax_theme);
        let mut result = Vec::with_capacity(lines.len());
        let mut terminated = String::new();

        for (idx, line) in lines.iter().enumerate() {
            if idx >= MAX_HIGHLIGHT_LINES || line.len() > MAX_SINGLE_LINE_BYTES {
                result.push(Vec::new());
                continue;
            }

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
    #[cfg(test)]
    pub fn highlight_file_diff(&self, file: &FileDiff) -> FileDiffHighlight {
        self.highlight_file_diff_with_theme(file, &Theme::foundry())
    }

    pub fn highlight_file_diff_with_theme(
        &self,
        file: &FileDiff,
        theme: &Theme,
    ) -> FileDiffHighlight {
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
            let highlighted = self.highlight_with_theme(old_path, &old_lines, theme);
            for (idx, spans) in old_indices.into_iter().zip(highlighted) {
                old_spans[idx] = spans;
            }
        }

        if !new_lines.is_empty() {
            let new_path = Path::new(&file.path);
            let highlighted = self.highlight_with_theme(new_path, &new_lines, theme);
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

fn to_syn(c: Rgb) -> SynColor {
    SynColor {
        r: c.r,
        g: c.g,
        b: c.b,
        a: 0xFF,
    }
}

fn scope_item(selector: &str, color: Rgb, style: Option<FontStyle>) -> Option<ThemeItem> {
    let scope = ScopeSelectors::from_str(selector).ok()?;
    Some(ThemeItem {
        scope,
        style: StyleModifier {
            foreground: Some(to_syn(color)),
            background: None,
            font_style: style,
        },
    })
}

/// Build a syntect `Theme` dynamically from F-Terminal's active `Theme` palette
/// so every built-in (and light/dark) theme produces legible, cohesive code colors.
pub fn build_syntax_theme(theme: &Theme) -> SyntaxTheme {
    let fg = theme.foreground;
    let bg = theme.background;
    let comment = theme.sidebar_text_dim;
    let red = theme.ansi[1];
    let green = theme.ansi[2];
    let yellow = theme.ansi[3];
    let blue = theme.ansi[4];
    let magenta = theme.ansi[5];
    let cyan = theme.ansi[6];
    let bright_yellow = theme.ansi[11];
    let accent = theme.accent;

    let rules = [
        (
            "comment, punctuation.definition.comment",
            comment,
            Some(FontStyle::ITALIC),
        ),
        (
            "string, string.quoted, string.template, string.unquoted",
            green,
            None,
        ),
        ("constant.character.escape", cyan, None),
        (
            "constant.numeric, constant.language, constant.other",
            bright_yellow,
            None,
        ),
        (
            "keyword, keyword.control, storage, storage.type, storage.modifier",
            magenta,
            None,
        ),
        ("keyword.operator", cyan, None),
        (
            "entity.name.function, support.function, variable.function",
            blue,
            None,
        ),
        (
            "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.interface, support.type, support.class",
            yellow,
            None,
        ),
        ("entity.name.tag, meta.tag", red, None),
        (
            "entity.other.attribute-name, entity.name.section",
            accent,
            None,
        ),
        (
            "meta.annotation, meta.decorator, variable.other.key",
            accent,
            None,
        ),
        ("variable.parameter, variable.other", fg, None),
        ("markup.heading", accent, Some(FontStyle::BOLD)),
        ("markup.bold", bright_yellow, Some(FontStyle::BOLD)),
        ("markup.italic", magenta, Some(FontStyle::ITALIC)),
        ("markup.raw, markup.inline.raw", green, None),
        ("markup.inserted", theme.diff_add_text, None),
        ("markup.deleted", theme.diff_remove_text, None),
        ("invalid, invalid.illegal", red, None),
    ];

    let scopes = rules
        .into_iter()
        .filter_map(|(sel, col, style)| scope_item(sel, col, style))
        .collect();

    SyntaxTheme {
        name: Some("F-Terminal Dynamic".to_owned()),
        author: Some("F-Terminal".to_owned()),
        settings: ThemeSettings {
            foreground: Some(to_syn(fg)),
            background: Some(to_syn(bg)),
            caret: Some(to_syn(theme.cursor)),
            selection: Some(to_syn(theme.selection)),
            ..ThemeSettings::default()
        },
        scopes,
    }
}

#[cfg(test)]
#[path = "tests/highlight.rs"]
mod tests;
