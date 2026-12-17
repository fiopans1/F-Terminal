pub mod color;
pub mod frame;
pub mod links;
pub mod program_status;
pub mod prompts;

use std::path::Path;
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Grid, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{Config as TermConfig, Term, TermDamage, TermMode};
use alacritty_terminal::vte::ansi::Color as AnsiColor;
use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;
use crate::term::color::Theme;
use crate::term::frame::Frame;
use crate::term::links::{LinkStatCache, TerminalLink};
use crate::term::program_status::{ProgramNotification, ProgramRecord, ProgramStatus};
use crate::term::prompts::PromptTracker;
use crate::workspace::PaneId;

/// Forwards VT state-machine events to the UI thread, tagged with the pane
/// that produced them. `Event::PtyWrite` replies (such as DSR `\x1b[6n` cursor
/// position reports) are buffered synchronously so the caller can write them
/// back to the PTY immediately before any queued user input or focus report.
#[derive(Clone)]
pub struct EventProxy {
    pane: PaneId,
    proxy: EventLoopProxy<UserEvent>,
    pty_writes: Arc<Mutex<Vec<String>>>,
}

impl EventProxy {
    pub fn new(pane: PaneId, proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            pane,
            proxy,
            pty_writes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn pty_writes(&self) -> Arc<Mutex<Vec<String>>> {
        Arc::clone(&self.pty_writes)
    }
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        let event = match event {
            Event::PtyWrite(text) => match self.pty_writes.lock() {
                Ok(mut queue) => {
                    queue.push(text);
                    return;
                }
                Err(_) => Event::PtyWrite(text),
            },
            other => other,
        };
        let _ = self.proxy.send_event(UserEvent::Term {
            pane: self.pane,
            event,
        });
    }
}

/// Size of the visible grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    pub cols: usize,
    pub lines: usize,
}

impl GridSize {
    /// PTYs use 16-bit dimensions. Keep malformed session data or absurd
    /// window sizes from allocating gigantic terminal grids.
    pub const MAX_COLS: usize = 4096;
    pub const MAX_LINES: usize = 4096;

    pub fn clamped(self) -> Self {
        Self {
            cols: self.cols.clamp(2, Self::MAX_COLS),
            lines: self.lines.clamp(1, Self::MAX_LINES),
        }
    }
}

/// The visible row that contains the cursor, plus one character per column.
/// Wide-character spacers are represented by spaces so the column index can be
/// used as a character index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputLine {
    pub row: usize,
    pub col: usize,
    pub text: String,
    /// First column after the cursor that contains non-blank text, or the
    /// terminal width. This is where a right prompt starts.
    pub right_limit: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Owns the VT parser and the terminal state (grid, scrollback, selection).
pub struct Terminal {
    term: Term<EventProxy>,
    parser: vte::ansi::Processor,
    program_status: ProgramStatus,
    prompt_tracker: PromptTracker,
    pty_writes: Arc<Mutex<Vec<String>>>,
    size: GridSize,
    scrollback_limit: usize,
    /// Number of scrollback lines replayed from a saved session that the newly
    /// spawned PTY (notably Windows ConPTY) has never seen.
    unshared_scrollback: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

pub struct SearchQuery {
    regex: RegexSearch,
    options: SearchOptions,
    ascii_literal: Option<Box<str>>,
}

impl SearchQuery {
    /// Compile a scrollback search query with explicit case, whole-word, and
    /// regular-expression flags. Returns `Ok(None)` for an empty query and
    /// `Err(message)` if `options.regex` is enabled and the pattern is invalid.
    pub fn compile(query: &str, options: SearchOptions) -> Result<Option<Self>, String> {
        if query.is_empty() {
            return Ok(None);
        }
        let pattern = build_search_pattern(query, options);
        let regex = RegexSearch::new(&pattern).map_err(|error| format!("{error:?}"))?;
        let ascii_literal = (!options.regex && query.is_ascii()).then(|| query.into());
        Ok(Some(Self {
            regex,
            options,
            ascii_literal,
        }))
    }

    /// Search literally, ignoring case until the query contains an uppercase character.
    #[cfg(test)]
    pub fn new(query: &str) -> Option<Self> {
        let options = SearchOptions {
            case_sensitive: query.chars().any(char::is_uppercase),
            whole_word: false,
            regex: false,
        };
        Self::compile(query, options).ok().flatten()
    }

    fn matches<T>(
        &mut self,
        term: &Term<T>,
        max_matches: usize,
    ) -> Vec<std::ops::RangeInclusive<Point>> {
        if max_matches == 0 {
            return Vec::new();
        }

        // Alacritty can treat adjacent cells as a line break on two-column grids.
        if term.columns() > 2
            && let Some(needle) = self.ascii_literal.as_deref()
            && let Some(matches) = Self::ascii_matches(term, needle, self.options, max_matches)
        {
            return matches;
        }

        let start = Point::new(term.topmost_line(), Column(0));
        let end = Point::new(term.bottommost_line(), term.last_column());
        let whole_word = self.options.whole_word;
        RegexIter::new(start, end, Direction::Right, term, &mut self.regex)
            .filter(|range| !whole_word || is_whole_word_match(term, range))
            .take(max_matches)
            .collect()
    }

    fn ascii_matches<T>(
        term: &Term<T>,
        needle: &str,
        options: SearchOptions,
        max_matches: usize,
    ) -> Option<Vec<std::ops::RangeInclusive<Point>>> {
        let fold_case = !options.case_sensitive;
        let lowered;
        let needle = if fold_case {
            lowered = needle.to_ascii_lowercase();
            lowered.as_str()
        } else {
            needle
        };
        let incompatible_flags = Flags::WRAPLINE
            | Flags::WIDE_CHAR
            | Flags::WIDE_CHAR_SPACER
            | Flags::LEADING_WIDE_CHAR_SPACER;
        let is_complex =
            |cell: &Cell| !cell.c.is_ascii() || cell.flags.intersects(incompatible_flags);
        let grid = term.grid();
        let mut matches = Vec::new();
        let mut row_text = String::with_capacity(term.columns());
        let mut line = term.topmost_line();
        while line <= term.bottommost_line() {
            row_text.clear();
            for cell in &grid[line] {
                if is_complex(cell) {
                    // A bounded RegexIter can report different ranges from the whole-grid matcher.
                    return None;
                }
                row_text.push(cell.c);
            }

            // A match ending at the previous row's last cell needs a plain next row
            // so the regex iterator can see the hard line break without skipping cells.
            if matches.len() == max_matches {
                break;
            }

            // Every byte maps to one column, including cells filled with spaces.
            if fold_case {
                row_text.make_ascii_lowercase();
            }
            let bytes = row_text.as_bytes();
            let first_is_word = needle
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_');
            let last_is_word = needle
                .bytes()
                .last()
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_');
            for (column, matched) in row_text.match_indices(needle) {
                if options.whole_word {
                    let prev_word = column > 0 && is_ascii_word_byte(bytes[column - 1]);
                    let end_col = column + matched.len();
                    let next_word = end_col < bytes.len() && is_ascii_word_byte(bytes[end_col]);
                    if (first_is_word && prev_word) || (last_is_word && next_word) {
                        continue;
                    }
                }
                let first = Point::new(line, Column(column));
                let last = Point::new(line, Column(column + matched.len() - 1));
                matches.push(first..=last);
                if matches.len() == max_matches {
                    break;
                }
            }
            if matches.len() == max_matches
                && matches
                    .last()
                    .is_some_and(|range| range.end().column < term.last_column())
            {
                break;
            }
            line += 1;
        }
        Some(matches)
    }
}

impl Terminal {
    pub fn new(size: GridSize, proxy: EventProxy, scrollback_lines: usize) -> Self {
        let scrollback_limit = scrollback_lines.max(1);
        let config = TermConfig {
            scrolling_history: scrollback_limit,
            // Kitty keyboard protocol is intentionally not advertised yet: the
            // input encoder below speaks the classic xterm protocol.
            kitty_keyboard: false,
            ..TermConfig::default()
        };

        let pty_writes = proxy.pty_writes();
        let term = Term::new(config, &size, proxy);

        Self {
            term,
            parser: vte::ansi::Processor::new(),
            program_status: ProgramStatus::default(),
            prompt_tracker: PromptTracker::new(size.lines),
            pty_writes,
            size,
            scrollback_limit,
            unshared_scrollback: 0,
        }
    }

    pub fn set_scrollback_limit(&mut self, scrollback_lines: usize) {
        let scrollback_lines = scrollback_lines.max(1);
        if scrollback_lines == self.scrollback_limit {
            return;
        }
        self.scrollback_limit = scrollback_lines;
        self.term.grid_mut().update_history(scrollback_lines);
        self.unshared_scrollback = self
            .unshared_scrollback
            .min(self.term.grid().history_size());
        self.prompt_tracker
            .prune_evicted(self.term.grid().history_size());
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        let before_history = self.term.grid().history_size();
        let before_scrolled = self.prompt_tracker.scrolled_lines();
        let was_alt = self.in_alt_screen();
        prompts::feed_tracked(
            &mut self.term,
            &mut self.parser,
            &mut self.program_status,
            &mut self.prompt_tracker,
            self.scrollback_limit,
            bytes,
        );
        if self.unshared_scrollback > 0 {
            let after_history = self.term.grid().history_size();
            if after_history < before_history {
                self.unshared_scrollback = self.unshared_scrollback.min(after_history);
            } else if !was_alt
                && !self.in_alt_screen()
                && before_history == self.scrollback_limit
                && after_history == self.scrollback_limit
            {
                let scrolled_delta =
                    (self.prompt_tracker.scrolled_lines() - before_scrolled).max(0) as usize;
                self.unshared_scrollback = self.unshared_scrollback.saturating_sub(scrolled_delta);
            }
        }
    }

    /// Drain VT protocol replies emitted synchronously during `feed` (such as
    /// DSR `\x1b[6n` cursor-position reports).
    pub fn take_pty_writes(&mut self) -> Vec<String> {
        self.pty_writes
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default()
    }

    /// Replay sanitized scrollback before the shell starts. This deliberately
    /// skips the program-status scanner: saved history is plain text and SGR,
    /// never OSC notifications or other protocol messages.
    pub fn restore_scrollback(&mut self, bytes: &[u8]) {
        restore_scrollback_into_term(&mut self.term, &mut self.parser, bytes);
        let _ = self.take_pty_writes();
        self.unshared_scrollback = self.term.grid().history_size();
        self.prompt_tracker.reset(self.size.lines);
    }

    /// Clone the complete grid (scrollback plus visible rows) so a background
    /// worker can turn it into ANSI without holding the UI thread.
    pub fn clone_grid(&self) -> Grid<Cell> {
        self.term.grid().clone()
    }

    pub fn in_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn program_status_revision(&self) -> u64 {
        self.program_status.revision()
    }

    pub fn has_program_status(&self) -> bool {
        self.program_status.has_records()
    }

    pub fn program_status(&self) -> Vec<ProgramRecord> {
        self.program_status.snapshot()
    }

    pub fn clear_active_program_status(&mut self) {
        self.program_status.clear_active();
    }

    pub fn take_program_status_replies(&mut self) -> Vec<String> {
        self.program_status.take_replies()
    }

    pub fn take_program_notifications(&mut self) -> Vec<ProgramNotification> {
        self.program_status.take_notifications()
    }

    pub fn take_cwd(&mut self) -> Option<std::path::PathBuf> {
        self.program_status.take_cwd()
    }

    pub fn resize(&mut self, size: GridSize) {
        self.resize_with_sync(size, cfg!(windows));
    }

    /// Resize the terminal grid. When `sync_unshared_scrollback` is enabled
    /// (Windows ConPTY), lines that only exist in locally restored scrollback
    /// are kept in scrollback when the viewport grows taller instead of being
    /// pulled onto the screen. Otherwise ConPTY—which has no knowledge of
    /// restored scrollback—keeps its cursor at the old row and immediately
    /// emits `\x1b[K\r\n...\x1b[<old_row>;1H`, scrolling blank rows onto the
    /// bottom and jumping the cursor up into the middle of the restored view.
    fn resize_with_sync(&mut self, size: GridSize, sync_unshared_scrollback: bool) {
        if size == self.size {
            return;
        }
        let prompt_snapshot = self.prompt_tracker.snapshot_for_resize(&self.term);
        resize_term_preserving_unshared_scrollback(
            &mut self.term,
            self.size,
            size,
            &mut self.unshared_scrollback,
            sync_unshared_scrollback,
        );
        self.size = size;
        self.prompt_tracker
            .apply_resize_snapshot(&self.term, prompt_snapshot, size.lines);
    }

    /// Scroll to the previous `OSC 133` prompt mark above the current viewport.
    pub fn jump_prev_prompt(&mut self) -> bool {
        let Some(offset) = self.prompt_tracker.prev_prompt_offset(&self.term) else {
            return false;
        };
        self.scroll_to_offset(offset)
    }

    /// Scroll to the next `OSC 133` prompt mark below the current viewport (or
    /// back to the live bottom).
    pub fn jump_next_prompt(&mut self) -> bool {
        let Some(offset) = self.prompt_tracker.next_prompt_offset(&self.term) else {
            return false;
        };
        self.scroll_to_offset(offset)
    }

    /// Extract the output text of the most recent command marked via `OSC 133`.
    pub fn last_command_output(&self) -> Option<String> {
        self.prompt_tracker.last_command_output(&self.term)
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// Snapshot of the cursor row, used by the completion engine. Returns
    /// `None` in the alternate screen, while scrolled back, or whenever there
    /// is text to the right of the cursor (right prompts, full-screen apps).
    pub fn input_line(&self) -> Option<InputLine> {
        input_line_from(&self.term, self.size)
    }

    /// Snapshot of the last `max_lines` non-empty visible viewport lines,
    /// used by Agent Mode's live terminal preview.
    pub fn tail_lines(&self, max_lines: usize) -> Vec<String> {
        tail_lines_from(&self.term, max_lines)
    }

    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    pub fn history_size(&self) -> usize {
        self.term.grid().history_size()
    }

    pub fn scroll(&mut self, scroll: Scroll) {
        self.term.scroll_display(scroll);
    }

    pub fn scroll_to_offset(&mut self, target_offset: usize) -> bool {
        let clamped = target_offset.min(self.history_size());
        let current = self.display_offset();
        if clamped == current {
            return false;
        }
        let delta = clamped as isize - current as isize;
        let delta = delta.clamp(i32::MIN as isize, i32::MAX as isize) as i32;
        self.term.scroll_display(Scroll::Delta(delta));
        self.display_offset() != current
    }

    pub fn scroll_to_point(&mut self, point: Point) -> bool {
        let previous = self.display_offset();
        self.term.scroll_to_point(point);
        self.display_offset() != previous
    }

    /// Find an OSC 8 hyperlink, plain URL, or (when `detect_files` is true)
    /// local `file:line:col` reference under a terminal cell.
    pub fn link_at_with_context(
        &self,
        point: Point,
        cwd: Option<&Path>,
        wsl_distro: Option<&str>,
        detect_files: bool,
        cache: Option<&mut LinkStatCache>,
    ) -> Option<(TerminalLink, std::ops::RangeInclusive<Point>)> {
        links::link_at_in_term_with_context(&self.term, point, cwd, wsl_distro, detect_files, cache)
    }

    /// Search the scrollback and visible screen, capping the result count.
    pub fn search_matches(
        &self,
        query: &mut SearchQuery,
        max_matches: usize,
    ) -> Vec<std::ops::RangeInclusive<Point>> {
        query.matches(&self.term, max_matches)
    }

    pub fn frame(&self, theme: &Theme) -> Frame {
        frame::build(&self.term, theme)
    }

    /// Update a cached frame using alacritty's per-line damage. Returns the
    /// viewport rows that changed. A full rebuild is forced when the display
    /// is scrolled back or the grid dimensions no longer match.
    pub fn update_frame(&mut self, theme: &Theme, frame: &mut Frame) -> Vec<usize> {
        let screen_lines = self.term.screen_lines();
        let cols = self.term.columns();
        let display_offset = self.term.grid().display_offset();
        if display_offset != 0 || frame.cols != cols || frame.rows.len() != screen_lines {
            *frame = frame::build(&self.term, theme);
            self.term.reset_damage();
            return (0..screen_lines).collect();
        }

        let damage = self.term.damage();
        let mut full = false;
        let rows: Vec<usize> = match damage {
            TermDamage::Full => {
                full = true;
                Vec::new()
            }
            TermDamage::Partial(lines) => lines
                .map(|line| line.line)
                .filter(|line| *line < screen_lines)
                .collect(),
        };
        self.term.reset_damage();

        if full {
            *frame = frame::build(&self.term, theme);
            return (0..screen_lines).collect();
        }
        if rows.is_empty() {
            return rows;
        }
        frame::update_rows(&self.term, theme, frame, &rows);
        rows
    }

    pub fn start_selection(&mut self, point: Point, side: Side) {
        self.term.selection = Some(Selection::new(SelectionType::Simple, point, side));
    }

    pub fn start_word_selection(&mut self, point: Point, side: Side) {
        self.term.selection = Some(Selection::new(SelectionType::Semantic, point, side));
    }

    pub fn update_selection(&mut self, point: Point, side: Side) {
        if let Some(selection) = &mut self.term.selection {
            selection.update(point, side);
        }
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    pub fn selection_to_string(&self) -> Option<String> {
        self.term.selection_to_string()
    }
}

fn restore_scrollback_into_term<T: EventListener>(
    term: &mut Term<T>,
    parser: &mut vte::ansi::Processor,
    bytes: &[u8],
) {
    parser.advance(term, bytes);
    // Guarantee that the new shell starts at column 0 of a clean, visible line
    // pinned to the bottom even if the saved file lacked a trailing CRLF or
    // left SGR/wrap state behind.
    let cursor = &term.grid().cursor;
    if cursor.point.column.0 != 0 || cursor.input_needs_wrap {
        parser.advance(term, b"\x1b[0m\r\n");
    }
    parser.advance(term, b"\x1b[0m\x1b[?25h");
    term.scroll_display(Scroll::Bottom);
}

fn resize_term_preserving_unshared_scrollback<T: EventListener>(
    term: &mut Term<T>,
    old_size: GridSize,
    size: GridSize,
    unshared_scrollback: &mut usize,
    sync_unshared_scrollback: bool,
) {
    if sync_unshared_scrollback
        && !term.mode().contains(TermMode::ALT_SCREEN)
        && size.lines > old_size.lines
        && *unshared_scrollback > 0
    {
        let lines_added = size.lines - old_size.lines;
        let old_history = term.grid().history_size();
        let shared_history = old_history.saturating_sub(*unshared_scrollback);
        let alacritty_pull = old_history.min(lines_added);
        let shared_pull = shared_history.min(lines_added);
        let extra_pull = alacritty_pull.saturating_sub(shared_pull);

        term.resize(GridSize {
            cols: old_size.cols,
            lines: size.lines,
        });
        if extra_pull > 0 {
            let grid = term.grid_mut();
            let shift = extra_pull.min(grid.cursor.point.line.0.max(0) as usize);
            if shift > 0 {
                grid.scroll_up::<AnsiColor>(&(Line(0)..Line(size.lines as i32)), shift);
                grid.cursor.point.line -= shift;
                grid.saved_cursor.point.line =
                    Line((grid.saved_cursor.point.line.0 - shift as i32).max(0));
            }
        }
        if size.cols != old_size.cols {
            term.resize(size);
        }
        *unshared_scrollback = (*unshared_scrollback).min(term.grid().history_size());
        return;
    }

    term.resize(size);
    *unshared_scrollback = (*unshared_scrollback).min(term.grid().history_size());
}

fn input_line_from<T: EventListener>(term: &Term<T>, size: GridSize) -> Option<InputLine> {
    let content = term.renderable_content();
    if content.mode.contains(TermMode::ALT_SCREEN) || content.display_offset != 0 {
        return None;
    }

    let cursor_point = content.cursor.point;
    let cursor_line = cursor_point.line.0;
    if cursor_line < 0 || cursor_line as usize >= size.lines {
        return None;
    }

    let mut chars = vec![' '; size.cols];
    let mut found = false;
    for indexed in content.display_iter {
        if indexed.point.line.0 != cursor_line {
            continue;
        }
        found = true;
        let column = indexed.point.column.0;
        if column >= chars.len() {
            continue;
        }
        let cell = indexed.cell;
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        chars[column] = if cell.flags.contains(Flags::HIDDEN) {
            ' '
        } else {
            cell.c
        };
    }

    if !found {
        return None;
    }

    let col = cursor_point.column.0.min(size.cols.saturating_sub(1));
    let right_limit = chars[col.saturating_add(1)..]
        .iter()
        .position(|character| *character != ' ')
        .map(|offset| col + 1 + offset)
        .unwrap_or(size.cols);

    Some(InputLine {
        row: cursor_line as usize,
        col,
        text: chars.into_iter().collect(),
        right_limit,
    })
}

fn tail_lines_from<T: EventListener>(term: &Term<T>, max_lines: usize) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let cols = term.columns();
    let screen_lines = term.screen_lines();
    if cols == 0 || screen_lines == 0 {
        return Vec::new();
    }

    let content = term.renderable_content();
    let mut rows: Vec<String> = Vec::with_capacity(screen_lines);
    let mut line = String::with_capacity(cols);

    for (index, indexed) in content.display_iter.enumerate() {
        if index > 0 && index % cols == 0 {
            rows.push(std::mem::take(&mut line));
        }
        let cell = indexed.cell;
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        if cell.flags.contains(Flags::HIDDEN) {
            line.push(' ');
        } else {
            line.push(cell.c);
        }
    }
    if !line.is_empty() && rows.len() < screen_lines {
        rows.push(line);
    }

    let mut trimmed: Vec<String> = rows
        .into_iter()
        .map(|row| row.trim_end().to_owned())
        .collect();
    while trimmed.last().is_some_and(String::is_empty) {
        trimmed.pop();
    }

    let keep_from = trimmed.len().saturating_sub(max_lines);
    trimmed.drain(..keep_from);
    trimmed
}

#[cfg(test)]
fn link_at_in_term<T: EventListener>(
    term: &Term<T>,
    point: Point,
) -> Option<(String, std::ops::RangeInclusive<Point>)> {
    let (link, range) = links::link_at_in_term_with_context(term, point, None, None, false, None)?;
    match link {
        TerminalLink::Url(uri) => Some((uri, range)),
        TerminalLink::File { .. } => None,
    }
}

fn build_search_pattern(query: &str, options: SearchOptions) -> String {
    let body = if options.regex {
        rewrite_word_boundaries(query)
    } else {
        regex_literal(query)
    };
    if options.case_sensitive {
        format!("(?-i)(?:{body})")
    } else {
        format!("(?i)(?:{body})")
    }
}

/// `alacritty_terminal`'s lazy DFA rejects Unicode `\b` / `\B` word boundaries.
/// Rewrite unescaped `\b` and `\B` outside `[...]` classes to ASCII-mode
/// `(?-u:\b)` / `(?-u:\B)` so common user regexes like `\berror\b` compile cleanly.
fn rewrite_word_boundaries(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(&next) = chars.peek() {
                    if !in_class && (next == 'b' || next == 'B') {
                        chars.next();
                        out.push_str("(?-u:\\");
                        out.push(next);
                        out.push(')');
                    } else {
                        out.push('\\');
                        out.push(chars.next().unwrap());
                    }
                } else {
                    out.push('\\');
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                if matches!(chars.peek(), Some('^')) {
                    out.push(chars.next().unwrap());
                }
                if matches!(chars.peek(), Some(']')) {
                    out.push(chars.next().unwrap());
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            other => out.push(other),
        }
    }
    out
}

fn is_ascii_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_whole_word_match<T>(term: &Term<T>, range: &std::ops::RangeInclusive<Point>) -> bool {
    let grid = term.grid();
    let start = *range.start();
    let end = *range.end();
    let first_ch = grid[start].c;
    let last_ch = grid[end].c;
    if is_word_char(first_ch) && prev_logical_char(term, start).is_some_and(is_word_char) {
        return false;
    }
    if is_word_char(last_ch) && next_logical_char(term, end).is_some_and(is_word_char) {
        return false;
    }
    true
}

fn prev_logical_char<T>(term: &Term<T>, mut point: Point) -> Option<char> {
    let grid = term.grid();
    let topmost = term.topmost_line();
    let last_col = term.last_column();
    loop {
        if point.column.0 > 0 {
            point.column.0 -= 1;
        } else if point.line > topmost {
            let prev_line = Line(point.line.0 - 1);
            if !grid[prev_line][last_col].flags.contains(Flags::WRAPLINE) {
                return None;
            }
            point = Point::new(prev_line, last_col);
        } else {
            return None;
        }
        let cell = &grid[point];
        if !cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            return Some(cell.c);
        }
    }
}

fn next_logical_char<T>(term: &Term<T>, mut point: Point) -> Option<char> {
    let grid = term.grid();
    let bottommost = term.bottommost_line();
    let last_col = term.last_column();
    loop {
        if point.column < last_col {
            point.column.0 += 1;
        } else if point.line < bottommost {
            if !grid[point.line][last_col].flags.contains(Flags::WRAPLINE) {
                return None;
            }
            point = Point::new(Line(point.line.0 + 1), Column(0));
        } else {
            return None;
        }
        let cell = &grid[point];
        if !cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            return Some(cell.c);
        }
    }
}

#[cfg(test)]
fn search_pattern(query: &str) -> String {
    build_search_pattern(
        query,
        SearchOptions {
            case_sensitive: query.chars().any(char::is_uppercase),
            whole_word: false,
            regex: false,
        },
    )
}

fn regex_literal(query: &str) -> String {
    let mut escaped = String::with_capacity(query.len());
    for character in query.chars() {
        if "\\.^$*+?()[]{}|".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

#[cfg(test)]
fn normalize_link(text: &str) -> Option<String> {
    links::normalize_url(text)
}

#[cfg(test)]
#[path = "../tests/term.rs"]
mod tests;
