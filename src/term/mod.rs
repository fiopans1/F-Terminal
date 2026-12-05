pub mod color;
pub mod frame;
pub mod program_status;

use std::sync::OnceLock;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Grid, Scroll};
use alacritty_terminal::index::{Column, Direction, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{Config as TermConfig, Term, TermDamage, TermMode};
use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;
use crate::term::color::Theme;
use crate::term::frame::Frame;
use crate::term::program_status::{ProgramNotification, ProgramRecord, ProgramStatus};
use crate::workspace::PaneId;

/// Forwards VT state-machine events to the UI thread, tagged with the pane
/// that produced them.
#[derive(Clone)]
pub struct EventProxy {
    pane: PaneId,
    proxy: EventLoopProxy<UserEvent>,
}

impl EventProxy {
    pub fn new(pane: PaneId, proxy: EventLoopProxy<UserEvent>) -> Self {
        Self { pane, proxy }
    }
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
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
    size: GridSize,
    scrollback_limit: usize,
}

pub struct SearchQuery {
    regex: RegexSearch,
    ascii_literal: Option<Box<str>>,
}

impl SearchQuery {
    /// Search literally, ignoring case until the query contains an uppercase character.
    pub fn new(query: &str) -> Option<Self> {
        if query.is_empty() {
            return None;
        }
        let regex = RegexSearch::new(&search_pattern(query)).ok()?;
        Some(Self {
            regex,
            ascii_literal: query.is_ascii().then(|| query.into()),
        })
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
            && let Some(matches) = Self::ascii_matches(term, needle, max_matches)
        {
            return matches;
        }

        let start = Point::new(term.topmost_line(), Column(0));
        let end = Point::new(term.bottommost_line(), term.last_column());
        RegexIter::new(start, end, Direction::Right, term, &mut self.regex)
            .take(max_matches)
            .collect()
    }

    fn ascii_matches<T>(
        term: &Term<T>,
        needle: &str,
        max_matches: usize,
    ) -> Option<Vec<std::ops::RangeInclusive<Point>>> {
        let fold_case = !needle.bytes().any(|byte| byte.is_ascii_uppercase());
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
            matches.extend(
                row_text
                    .match_indices(needle)
                    .take(max_matches - matches.len())
                    .map(|(column, matched)| {
                        let first = Point::new(line, Column(column));
                        let last = Point::new(line, Column(column + matched.len() - 1));
                        first..=last
                    }),
            );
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

        let term = Term::new(config, &size, proxy);

        Self {
            term,
            parser: vte::ansi::Processor::new(),
            program_status: ProgramStatus::default(),
            size,
            scrollback_limit,
        }
    }

    pub fn set_scrollback_limit(&mut self, scrollback_lines: usize) {
        let scrollback_lines = scrollback_lines.max(1);
        if scrollback_lines == self.scrollback_limit {
            return;
        }
        self.scrollback_limit = scrollback_lines;
        self.term.grid_mut().update_history(scrollback_lines);
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.program_status.feed(bytes);
        self.parser.advance(&mut self.term, bytes);
    }

    /// Replay sanitized scrollback before the shell starts. This deliberately
    /// skips the program-status scanner: saved history is plain text and SGR,
    /// never OSC notifications or other protocol messages.
    pub fn restore_scrollback(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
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
        if size != self.size {
            self.term.resize(size);
            self.size = size;
        }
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

    /// Find an OSC 8 hyperlink or a plain URL under a terminal cell.
    pub fn link_at(&self, point: Point) -> Option<(String, std::ops::RangeInclusive<Point>)> {
        link_at_in_term(&self.term, point)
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

fn link_at_in_term<T: EventListener>(
    term: &Term<T>,
    point: Point,
) -> Option<(String, std::ops::RangeInclusive<Point>)> {
    if let Some(link) = term.grid()[point].hyperlink() {
        let uri = link.uri().to_owned();
        if is_link_uri(&uri) {
            let mut start = point;
            while start.column.0 > 0 {
                let previous = Point::new(start.line, Column(start.column.0 - 1));
                if term.grid()[previous]
                    .hyperlink()
                    .is_some_and(|other| other == link)
                {
                    start = previous;
                } else {
                    break;
                }
            }

            let last_column = term.last_column().0;
            let mut end = point;
            while end.column.0 < last_column {
                let next = Point::new(end.line, Column(end.column.0 + 1));
                if term.grid()[next]
                    .hyperlink()
                    .is_some_and(|other| other == link)
                {
                    end = next;
                } else {
                    break;
                }
            }
            return Some((uri, start..=end));
        }
    }

    let start = term.line_search_left(point);
    let end = term.line_search_right(point);
    static LINK_REGEX: OnceLock<Option<RegexSearch>> = OnceLock::new();
    let template = LINK_REGEX
        .get_or_init(|| RegexSearch::new(r"(?:https?://|www\.)[^\s]+|mailto:[^\s]+").ok());
    let mut regex = template.clone()?;
    let iter = RegexIter::new(start, end, Direction::Right, term, &mut regex);
    for matched in iter {
        if matched.contains(&point) {
            let text = term.bounds_to_string(*matched.start(), *matched.end());
            if let Some(uri) = normalize_link(&text) {
                return Some((uri, matched));
            }
        }
    }
    None
}

fn search_pattern(query: &str) -> String {
    if query.chars().any(char::is_uppercase) {
        regex_literal(query)
    } else {
        format!("(?i){}", regex_literal(query))
    }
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

fn is_link_uri(uri: &str) -> bool {
    uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with("mailto:")
}

fn normalize_link(text: &str) -> Option<String> {
    let mut text = text.trim();
    loop {
        let last = text.chars().last()?;
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => {
                text.chars().filter(|character| *character == ')').count()
                    > text.chars().filter(|character| *character == '(').count()
            }
            ']' => {
                text.chars().filter(|character| *character == ']').count()
                    > text.chars().filter(|character| *character == '[').count()
            }
            '}' => {
                text.chars().filter(|character| *character == '}').count()
                    > text.chars().filter(|character| *character == '{').count()
            }
            _ => false,
        };
        if !strip {
            break;
        }
        text = &text[..text.len() - last.len_utf8()];
        text = text.trim_end();
    }

    if text.starts_with("www.") {
        Some(format!("https://{text}"))
    } else if is_link_uri(text) {
        Some(text.to_owned())
    } else {
        None
    }
}

#[cfg(test)]
#[path = "../tests/term.rs"]
mod tests;
