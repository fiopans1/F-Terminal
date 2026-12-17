//! `OSC 133` shell integration prompt/command tracking.
//!
//! Tracks exact primary-screen line coordinates across full scrollback
//! eviction, `CSI 2 J` / `CSI 3 J`, `ESC c`, alternate-screen transitions,
//! `CSI ? 2026 h` synchronized updates, and terminal resize/reflow.

use std::collections::VecDeque;
use std::ops::Range;

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{BidirectionalIterator, Dimensions, GridCell};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{
    self, Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink,
    KeyboardModes, KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys,
    NamedPrivateMode, PrivateMode, Rgb, ScpCharPath, ScpUpdateMode, StandardCharset,
    TabulationClearMode,
};
use winit::window::CursorIcon;

use crate::term::program_status::ShellMark;

const MAX_PROMPT_MARKS: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptMark {
    /// Absolute primary-screen line coordinate where `OSC 133;A` fired.
    pub prompt_line: i64,
    pub command_line: Option<i64>,
    pub output_start_line: Option<i64>,
    pub output_end_line: Option<i64>,
    pub exit_code: Option<i32>,
}

/// Snapshot of logical-line offsets relative to the cursor's logical line,
/// captured before a terminal resize/reflow so marks stay anchored afterwards.
#[derive(Clone, Debug)]
pub struct ResizeSnapshot {
    marks: Vec<LogicalPromptMark>,
}

#[derive(Clone, Debug)]
struct LogicalPromptMark {
    prompt_rel: i64,
    command_rel: Option<i64>,
    output_start_rel: Option<i64>,
    output_end_rel: Option<i64>,
    exit_code: Option<i32>,
}

pub struct PromptTracker {
    /// Total lines pushed off the top of the primary screen since creation/reset.
    scrolled_lines: i64,
    /// Mirrored primary scroll region `[top..bottom)` in screen-row coordinates.
    scroll_region: Range<i32>,
    marks: VecDeque<PromptMark>,
    /// Marks received while `CSI ? 2026 h` synchronized update is active.
    deferred_marks: Vec<ShellMark>,
}

impl PromptTracker {
    pub fn new(screen_lines: usize) -> Self {
        Self {
            scrolled_lines: 0,
            scroll_region: 0..(screen_lines as i32),
            marks: VecDeque::new(),
            deferred_marks: Vec::new(),
        }
    }

    pub fn reset(&mut self, screen_lines: usize) {
        self.scrolled_lines = 0;
        self.scroll_region = 0..(screen_lines as i32);
        self.marks.clear();
        self.deferred_marks.clear();
    }

    pub fn scrolled_lines(&self) -> i64 {
        self.scrolled_lines
    }

    #[cfg(test)]
    pub fn marks(&self) -> &VecDeque<PromptMark> {
        &self.marks
    }

    /// Record an `OSC 133` mark at the terminal's current cursor position.
    /// Marks emitted in the alternate screen are ignored; marks emitted during
    /// synchronized output (`CSI ? 2026 h`) can be deferred until the sync ends.
    pub fn record_mark<T: EventListener>(&mut self, term: &Term<T>, mark: ShellMark, defer: bool) {
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        if defer {
            if self.deferred_marks.len() < 64 {
                self.deferred_marks.push(mark);
            }
            return;
        }
        self.apply_mark_now(term, mark);
    }

    /// Flush any marks deferred during a synchronized update once `sync_timeout` clears.
    pub fn flush_deferred<T: EventListener>(&mut self, term: &Term<T>) {
        if self.deferred_marks.is_empty() || term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let pending = std::mem::take(&mut self.deferred_marks);
        for mark in pending {
            self.apply_mark_now(term, mark);
        }
    }

    fn apply_mark_now<T: EventListener>(&mut self, term: &Term<T>, mark: ShellMark) {
        let cursor = term.grid().cursor.point;
        let cursor_abs = self.scrolled_lines + cursor.line.0 as i64;
        let cursor_col = cursor.column.0;

        match mark {
            ShellMark::PromptStart => {
                // Avoid duplicate PromptStart on the exact same line (e.g. prompt redraw).
                if let Some(last) = self.marks.back_mut()
                    && last.prompt_line == cursor_abs
                    && last.output_start_line.is_none()
                {
                    return;
                }
                self.marks.push_back(PromptMark {
                    prompt_line: cursor_abs,
                    command_line: None,
                    output_start_line: None,
                    output_end_line: None,
                    exit_code: None,
                });
                while self.marks.len() > MAX_PROMPT_MARKS {
                    self.marks.pop_front();
                }
            }
            ShellMark::CommandStart => {
                if let Some(last) = self.marks.back_mut()
                    && last.output_start_line.is_none()
                {
                    last.command_line = Some(cursor_abs);
                }
            }
            ShellMark::OutputStart => {
                if let Some(last) = self.marks.back_mut()
                    && last.output_start_line.is_none()
                {
                    // If `133;C` was emitted before the trailing newline on the
                    // command row itself, command output begins on the next row.
                    let start_line = if cursor_col > 0 && last.command_line == Some(cursor_abs) {
                        cursor_abs + 1
                    } else {
                        cursor_abs
                    };
                    last.output_start_line = Some(start_line);
                }
            }
            ShellMark::CommandEnd(code) => {
                if let Some(last) = self.marks.back_mut()
                    && last.output_end_line.is_none()
                {
                    last.exit_code = code;
                    if let Some(start) = last.output_start_line {
                        let end_line = if cursor_col == 0 {
                            cursor_abs - 1
                        } else {
                            cursor_abs
                        };
                        if end_line >= start {
                            last.output_end_line = Some(end_line);
                        } else {
                            // Command produced no output lines.
                            last.output_start_line = None;
                            last.output_end_line = None;
                        }
                    }
                }
            }
        }
        self.prune_evicted(term.grid().history_size());
    }

    /// Drop any marks whose lines have scrolled beyond `history_size`.
    pub fn prune_evicted(&mut self, history_size: usize) {
        let min_abs = self.scrolled_lines - history_size as i64;
        while let Some(front) = self.marks.front() {
            let max_kept = front
                .output_end_line
                .or(front.output_start_line)
                .or(front.command_line)
                .unwrap_or(front.prompt_line);
            if max_kept < min_abs {
                self.marks.pop_front();
            } else {
                break;
            }
        }
    }

    /// Prune marks that lived in scrollback (`grid_line < 0`) after `CSI 3 J`.
    pub fn prune_scrollback(&mut self) {
        let min_abs = self.scrolled_lines;
        self.marks.retain(|mark| {
            let max_kept = mark
                .output_end_line
                .or(mark.output_start_line)
                .or(mark.command_line)
                .unwrap_or(mark.prompt_line);
            max_kept >= min_abs
        });
    }

    /// Capture logical-line positions before `term.resize(...)`.
    pub fn snapshot_for_resize<T: EventListener>(&self, term: &Term<T>) -> Option<ResizeSnapshot> {
        if self.marks.is_empty() || term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let table = LogicalLineTable::build(term);
        let cursor_logical = table.logical_of(term.grid().cursor.point.line)? as i64;

        let to_rel = |abs: i64| -> Option<i64> {
            let line =
                Line((abs - self.scrolled_lines).clamp(i32::MIN as i64, i32::MAX as i64) as i32);
            table
                .logical_of(line)
                .map(|idx| idx as i64 - cursor_logical)
        };

        let mut marks = Vec::with_capacity(self.marks.len());
        for mark in &self.marks {
            let Some(prompt_rel) = to_rel(mark.prompt_line) else {
                continue;
            };
            marks.push(LogicalPromptMark {
                prompt_rel,
                command_rel: mark.command_line.and_then(to_rel),
                output_start_rel: mark.output_start_line.and_then(to_rel),
                output_end_rel: mark.output_end_line.and_then(to_rel),
                exit_code: mark.exit_code,
            });
        }
        Some(ResizeSnapshot { marks })
    }

    /// Remap marks after `term.resize(...)` using the captured logical-line snapshot.
    pub fn apply_resize_snapshot<T: EventListener>(
        &mut self,
        term: &Term<T>,
        snapshot: Option<ResizeSnapshot>,
        new_screen_lines: usize,
    ) {
        self.scroll_region = 0..(new_screen_lines as i32);
        let Some(snapshot) = snapshot else {
            self.prune_evicted(term.grid().history_size());
            return;
        };
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let table = LogicalLineTable::build(term);
        let Some(cursor_logical) = table.logical_of(term.grid().cursor.point.line) else {
            self.marks.clear();
            return;
        };
        let cursor_logical = cursor_logical as i64;

        let from_rel_first = |rel: i64| -> Option<i64> {
            let target = usize::try_from(cursor_logical + rel).ok()?;
            let line = table.first_line_of(target)?;
            Some(self.scrolled_lines + line.0 as i64)
        };
        let from_rel_last = |rel: i64| -> Option<i64> {
            let target = usize::try_from(cursor_logical + rel).ok()?;
            let line = table.last_line_of(target)?;
            Some(self.scrolled_lines + line.0 as i64)
        };

        self.marks.clear();
        for item in snapshot.marks {
            let Some(prompt_line) = from_rel_first(item.prompt_rel) else {
                continue;
            };
            let command_line = item.command_rel.and_then(from_rel_first);
            let output_start_line = item.output_start_rel.and_then(from_rel_first);
            let output_end_line = item.output_end_rel.and_then(from_rel_last);
            self.marks.push_back(PromptMark {
                prompt_line,
                command_line,
                output_start_line,
                output_end_line,
                exit_code: item.exit_code,
            });
        }
        self.prune_evicted(term.grid().history_size());
    }

    /// Compute the target `display_offset` to jump to the previous prompt above
    /// the current viewport top.
    pub fn prev_prompt_offset<T: EventListener>(&self, term: &Term<T>) -> Option<usize> {
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let history = term.grid().history_size();
        if history == 0 {
            return None;
        }
        let current_offset = term.grid().display_offset();
        let viewport_top_abs = self.scrolled_lines - current_offset as i64;
        let min_abs = self.scrolled_lines - history as i64;

        let mark = self
            .marks
            .iter()
            .rev()
            .find(|m| m.prompt_line < viewport_top_abs && m.prompt_line >= min_abs)?;
        let target = (self.scrolled_lines - mark.prompt_line).clamp(0, history as i64) as usize;
        (target != current_offset).then_some(target)
    }

    /// Compute the target `display_offset` to jump to the next prompt below the
    /// current viewport top (or back to bottom when past the last scrolled prompt).
    pub fn next_prompt_offset<T: EventListener>(&self, term: &Term<T>) -> Option<usize> {
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let current_offset = term.grid().display_offset();
        if current_offset == 0 {
            return None;
        }
        let history = term.grid().history_size();
        let viewport_top_abs = self.scrolled_lines - current_offset as i64;

        if let Some(mark) = self.marks.iter().find(|m| m.prompt_line > viewport_top_abs) {
            let target = (self.scrolled_lines - mark.prompt_line).clamp(0, history as i64) as usize;
            return (target != current_offset).then_some(target);
        }
        Some(0)
    }

    /// Extract the text of the most recent command's output (completed or
    /// currently running) from the terminal grid, joining soft-wrapped rows.
    pub fn last_command_output<T: EventListener>(&self, term: &Term<T>) -> Option<String> {
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let mark = self
            .marks
            .iter()
            .rev()
            .find(|m| m.output_start_line.is_some())?;
        let start_abs = mark.output_start_line?;
        let end_abs = mark
            .output_end_line
            .unwrap_or_else(|| self.scrolled_lines + term.grid().cursor.point.line.0 as i64);
        if end_abs < start_abs {
            return None;
        }

        let topmost = term.topmost_line().0 as i64;
        let bottommost = term.bottommost_line().0 as i64;
        let start_rel = (start_abs - self.scrolled_lines).max(topmost);
        let end_rel = (end_abs - self.scrolled_lines).min(bottommost);
        if end_rel < start_rel {
            return None;
        }

        let grid = term.grid();
        let cols = term.columns();
        if cols == 0 {
            return None;
        }
        let last_col = Column(cols - 1);
        let mut out = String::new();
        let mut row_buf = String::with_capacity(cols);

        for raw_line in start_rel..=end_rel {
            let line = Line(raw_line as i32);
            let row = &grid[line];
            let wrapped = row[last_col].flags.contains(Flags::WRAPLINE);
            row_buf.clear();
            for cell in &row[..] {
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                if cell.flags.contains(Flags::HIDDEN) {
                    row_buf.push(' ');
                } else {
                    row_buf.push(cell.c);
                }
                if let Some(zerowidth) = cell.zerowidth() {
                    for &zw in zerowidth {
                        row_buf.push(zw);
                    }
                }
            }
            if wrapped {
                out.push_str(&row_buf);
            } else {
                out.push_str(row_buf.trim_end());
                if raw_line < end_rel {
                    out.push('\n');
                }
            }
        }
        let trimmed = out.trim_end_matches('\n');
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }
}

struct LogicalLineTable {
    topmost: i32,
    row_to_logical: Vec<usize>,
    logical_bounds: Vec<(Line, Line)>,
}

impl LogicalLineTable {
    fn build<T: EventListener>(term: &Term<T>) -> Self {
        let topmost = term.topmost_line().0;
        let bottommost = term.bottommost_line().0;
        let cols = term.columns();
        let count = (bottommost - topmost + 1).max(0) as usize;
        let mut row_to_logical = Vec::with_capacity(count);
        let mut logical_bounds: Vec<(Line, Line)> = Vec::new();
        if count == 0 || cols == 0 {
            return Self {
                topmost,
                row_to_logical,
                logical_bounds,
            };
        }
        let grid = term.grid();
        let last_col = Column(cols - 1);
        let mut prev_wrapped = false;
        for raw in topmost..=bottommost {
            let line = Line(raw);
            if prev_wrapped && let Some(last) = logical_bounds.last_mut() {
                last.1 = line;
            } else {
                logical_bounds.push((line, line));
            }
            row_to_logical.push(logical_bounds.len() - 1);
            prev_wrapped = grid[line][last_col].flags.contains(Flags::WRAPLINE);
        }
        Self {
            topmost,
            row_to_logical,
            logical_bounds,
        }
    }

    fn logical_of(&self, line: Line) -> Option<usize> {
        let idx = usize::try_from(line.0 - self.topmost).ok()?;
        self.row_to_logical.get(idx).copied()
    }

    fn first_line_of(&self, logical: usize) -> Option<Line> {
        self.logical_bounds.get(logical).map(|(first, _)| *first)
    }

    fn last_line_of(&self, logical: usize) -> Option<Line> {
        self.logical_bounds.get(logical).map(|(_, last)| *last)
    }
}

/// Zero-cost `vte::ansi::Handler` wrapper around `&mut Term<T>` that tracks
/// exact primary-screen line scrolls even after scrollback reaches its limit.
pub struct TrackingHandler<'a, T: EventListener> {
    term: &'a mut Term<T>,
    tracker: &'a mut PromptTracker,
    scrollback_limit: usize,
}

impl<'a, T: EventListener> TrackingHandler<'a, T> {
    pub fn new(
        term: &'a mut Term<T>,
        tracker: &'a mut PromptTracker,
        scrollback_limit: usize,
    ) -> Self {
        Self {
            term,
            tracker,
            scrollback_limit,
        }
    }

    #[inline]
    fn in_alt(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    #[inline]
    fn add_scroll(&mut self, lines: usize) {
        if lines > 0 {
            self.tracker.scrolled_lines += lines as i64;
        }
    }

    fn clear_viewport_positions(&self) -> usize {
        let grid = self.term.grid();
        let screen_lines = self.term.screen_lines();
        let cols = self.term.columns();
        if screen_lines == 0 || cols == 0 {
            return 0;
        }
        let end = Point::new(Line(screen_lines as i32 - 1), Column(cols));
        let mut iter = grid.iter_from(end);
        while let Some(cell) = iter.prev() {
            if !cell.is_empty() || cell.point.line < 0 {
                break;
            }
        }
        (iter.point().line.0 + 1).max(0) as usize
    }
}

impl<T: EventListener> Handler for TrackingHandler<'_, T> {
    fn set_title(&mut self, title: Option<String>) {
        self.term.set_title(title);
    }

    fn set_cursor_style(&mut self, style: Option<CursorStyle>) {
        self.term.set_cursor_style(style);
    }

    fn set_cursor_shape(&mut self, shape: CursorShape) {
        self.term.set_cursor_shape(shape);
    }

    fn input(&mut self, c: char) {
        let in_alt = self.in_alt();
        let before_history = self.term.grid().history_size();
        let may_wrap_scroll = !in_alt
            && before_history >= self.scrollback_limit
            && self.tracker.scroll_region.start == 0
            && self.term.grid().cursor.point.line.0 + 1 == self.tracker.scroll_region.end
            && self.term.mode().contains(TermMode::LINE_WRAP);

        let before_col = self.term.grid().cursor.point.column.0;
        let before_needs_wrap = self.term.grid().cursor.input_needs_wrap;

        self.term.input(c);

        if in_alt {
            return;
        }
        let after_history = self.term.grid().history_size();
        if after_history > before_history {
            self.add_scroll(after_history - before_history);
        } else if may_wrap_scroll {
            let after_col = self.term.grid().cursor.point.column.0;
            let after_needs_wrap = self.term.grid().cursor.input_needs_wrap;
            let wrapped = if before_needs_wrap {
                // Any non-zero-width character wraps immediately when input_needs_wrap is set.
                !after_needs_wrap || after_col != before_col || !c.is_control()
            } else {
                // A wide character at the last column wraps onto the next line.
                after_col < before_col
            };
            if wrapped {
                // Double-check against combining/zero-width chars when before_needs_wrap
                // stayed true on the same column: wide chars on a 2-col grid reset row.
                let unchanged_combiner = before_needs_wrap
                    && after_needs_wrap
                    && after_col == before_col
                    && self.term.columns() > 2;
                if !unchanged_combiner {
                    self.add_scroll(1);
                }
            }
        }
    }

    fn goto(&mut self, line: i32, col: usize) {
        self.term.goto(line, col);
    }

    fn goto_line(&mut self, line: i32) {
        self.term.goto_line(line);
    }

    fn goto_col(&mut self, col: usize) {
        self.term.goto_col(col);
    }

    fn insert_blank(&mut self, count: usize) {
        self.term.insert_blank(count);
    }

    fn move_up(&mut self, rows: usize) {
        self.term.move_up(rows);
    }

    fn move_down(&mut self, rows: usize) {
        self.term.move_down(rows);
    }

    fn identify_terminal(&mut self, intermediate: Option<char>) {
        self.term.identify_terminal(intermediate);
    }

    fn device_status(&mut self, arg: usize) {
        self.term.device_status(arg);
    }

    fn move_forward(&mut self, col: usize) {
        self.term.move_forward(col);
    }

    fn move_backward(&mut self, col: usize) {
        self.term.move_backward(col);
    }

    fn move_down_and_cr(&mut self, row: usize) {
        self.term.move_down_and_cr(row);
    }

    fn move_up_and_cr(&mut self, row: usize) {
        self.term.move_up_and_cr(row);
    }

    fn put_tab(&mut self, count: u16) {
        self.term.put_tab(count);
    }

    fn backspace(&mut self) {
        self.term.backspace();
    }

    fn carriage_return(&mut self) {
        self.term.carriage_return();
    }

    fn linefeed(&mut self) {
        let in_alt = self.in_alt();
        let will_scroll = !in_alt
            && self.tracker.scroll_region.start == 0
            && self.term.grid().cursor.point.line.0 + 1 == self.tracker.scroll_region.end;
        let before_history = self.term.grid().history_size();
        self.term.linefeed();
        if !in_alt {
            let after_history = self.term.grid().history_size();
            if after_history > before_history {
                self.add_scroll(after_history - before_history);
            } else if will_scroll {
                self.add_scroll(1);
            }
        }
    }

    fn bell(&mut self) {
        self.term.bell();
    }

    fn substitute(&mut self) {
        self.term.substitute();
    }

    fn newline(&mut self) {
        let in_alt = self.in_alt();
        let will_scroll = !in_alt
            && self.tracker.scroll_region.start == 0
            && self.term.grid().cursor.point.line.0 + 1 == self.tracker.scroll_region.end;
        let before_history = self.term.grid().history_size();
        self.term.newline();
        if !in_alt {
            let after_history = self.term.grid().history_size();
            if after_history > before_history {
                self.add_scroll(after_history - before_history);
            } else if will_scroll {
                self.add_scroll(1);
            }
        }
    }

    fn set_horizontal_tabstop(&mut self) {
        self.term.set_horizontal_tabstop();
    }

    fn scroll_up(&mut self, lines: usize) {
        let in_alt = self.in_alt();
        let before_history = self.term.grid().history_size();
        let region_len =
            (self.tracker.scroll_region.end - self.tracker.scroll_region.start).max(0) as usize;
        let will_scroll = !in_alt && self.tracker.scroll_region.start == 0;
        self.term.scroll_up(lines);
        if !in_alt {
            let after_history = self.term.grid().history_size();
            if after_history > before_history {
                self.add_scroll(after_history - before_history);
            } else if will_scroll {
                self.add_scroll(lines.min(region_len));
            }
        }
    }

    fn scroll_down(&mut self, lines: usize) {
        self.term.scroll_down(lines);
    }

    fn insert_blank_lines(&mut self, count: usize) {
        self.term.insert_blank_lines(count);
    }

    fn delete_lines(&mut self, count: usize) {
        let in_alt = self.in_alt();
        let before_history = self.term.grid().history_size();
        let cursor_line = self.term.grid().cursor.point.line.0;
        let will_scroll = !in_alt
            && cursor_line == 0
            && self.tracker.scroll_region.start == 0
            && cursor_line < self.tracker.scroll_region.end;
        let region_len =
            (self.tracker.scroll_region.end - self.tracker.scroll_region.start).max(0) as usize;
        self.term.delete_lines(count);
        if !in_alt {
            let after_history = self.term.grid().history_size();
            if after_history > before_history {
                self.add_scroll(after_history - before_history);
            } else if will_scroll {
                self.add_scroll(count.min(region_len));
            }
        }
    }

    fn erase_chars(&mut self, count: usize) {
        self.term.erase_chars(count);
    }

    fn delete_chars(&mut self, count: usize) {
        self.term.delete_chars(count);
    }

    fn move_backward_tabs(&mut self, count: u16) {
        self.term.move_backward_tabs(count);
    }

    fn move_forward_tabs(&mut self, count: u16) {
        self.term.move_forward_tabs(count);
    }

    fn save_cursor_position(&mut self) {
        self.term.save_cursor_position();
    }

    fn restore_cursor_position(&mut self) {
        self.term.restore_cursor_position();
    }

    fn clear_line(&mut self, mode: LineClearMode) {
        self.term.clear_line(mode);
    }

    fn clear_screen(&mut self, mode: ClearMode) {
        let in_alt = self.in_alt();
        let is_all = matches!(mode, ClearMode::All);
        let is_saved = matches!(mode, ClearMode::Saved);
        let positions = if !in_alt && is_all {
            self.clear_viewport_positions()
        } else {
            0
        };
        self.term.clear_screen(mode);
        if !in_alt {
            if is_all {
                self.add_scroll(positions);
            } else if is_saved {
                self.tracker.prune_scrollback();
            }
        }
    }

    fn clear_tabs(&mut self, mode: TabulationClearMode) {
        self.term.clear_tabs(mode);
    }

    fn set_tabs(&mut self, interval: u16) {
        self.term.set_tabs(interval);
    }

    fn reset_state(&mut self) {
        self.term.reset_state();
        let screen_lines = self.term.screen_lines();
        self.tracker.reset(screen_lines);
    }

    fn reverse_index(&mut self) {
        self.term.reverse_index();
    }

    fn terminal_attribute(&mut self, attr: Attr) {
        self.term.terminal_attribute(attr);
    }

    fn set_mode(&mut self, mode: Mode) {
        self.term.set_mode(mode);
    }

    fn unset_mode(&mut self, mode: Mode) {
        self.term.unset_mode(mode);
    }

    fn report_mode(&mut self, mode: Mode) {
        self.term.report_mode(mode);
    }

    fn set_private_mode(&mut self, mode: PrivateMode) {
        if !self.in_alt() && matches!(mode, PrivateMode::Named(NamedPrivateMode::ColumnMode)) {
            self.tracker.scroll_region = 0..(self.term.screen_lines() as i32);
        }
        self.term.set_private_mode(mode);
    }

    fn unset_private_mode(&mut self, mode: PrivateMode) {
        if !self.in_alt() && matches!(mode, PrivateMode::Named(NamedPrivateMode::ColumnMode)) {
            self.tracker.scroll_region = 0..(self.term.screen_lines() as i32);
        }
        self.term.unset_private_mode(mode);
    }

    fn report_private_mode(&mut self, mode: PrivateMode) {
        self.term.report_private_mode(mode);
    }

    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        self.term.set_scrolling_region(top, bottom);
        if !self.in_alt() {
            let screen_lines = self.term.screen_lines();
            let top = top.max(1);
            let bottom = bottom.unwrap_or(screen_lines).min(screen_lines);
            if top < bottom {
                self.tracker.scroll_region = (top - 1) as i32..bottom as i32;
            }
        }
    }

    fn set_keypad_application_mode(&mut self) {
        self.term.set_keypad_application_mode();
    }

    fn unset_keypad_application_mode(&mut self) {
        self.term.unset_keypad_application_mode();
    }

    fn set_active_charset(&mut self, index: CharsetIndex) {
        self.term.set_active_charset(index);
    }

    fn configure_charset(&mut self, index: CharsetIndex, charset: StandardCharset) {
        self.term.configure_charset(index, charset);
    }

    fn set_color(&mut self, index: usize, color: Rgb) {
        self.term.set_color(index, color);
    }

    fn dynamic_color_sequence(&mut self, prefix: String, index: usize, terminator: &str) {
        self.term.dynamic_color_sequence(prefix, index, terminator);
    }

    fn reset_color(&mut self, index: usize) {
        self.term.reset_color(index);
    }

    fn clipboard_store(&mut self, clipboard: u8, base64: &[u8]) {
        self.term.clipboard_store(clipboard, base64);
    }

    fn clipboard_load(&mut self, clipboard: u8, terminator: &str) {
        self.term.clipboard_load(clipboard, terminator);
    }

    fn decaln(&mut self) {
        self.term.decaln();
    }

    fn push_title(&mut self) {
        self.term.push_title();
    }

    fn pop_title(&mut self) {
        self.term.pop_title();
    }

    fn text_area_size_pixels(&mut self) {
        self.term.text_area_size_pixels();
    }

    fn text_area_size_chars(&mut self) {
        self.term.text_area_size_chars();
    }

    fn set_hyperlink(&mut self, hyperlink: Option<Hyperlink>) {
        self.term.set_hyperlink(hyperlink);
    }

    fn set_mouse_cursor_icon(&mut self, cursor: CursorIcon) {
        self.term.set_mouse_cursor_icon(cursor);
    }

    fn report_keyboard_mode(&mut self) {
        self.term.report_keyboard_mode();
    }

    fn push_keyboard_mode(&mut self, mode: KeyboardModes) {
        self.term.push_keyboard_mode(mode);
    }

    fn pop_keyboard_modes(&mut self, to_pop: u16) {
        self.term.pop_keyboard_modes(to_pop);
    }

    fn set_keyboard_mode(&mut self, mode: KeyboardModes, behavior: KeyboardModesApplyBehavior) {
        self.term.set_keyboard_mode(mode, behavior);
    }

    fn set_modify_other_keys(&mut self, mode: ModifyOtherKeys) {
        self.term.set_modify_other_keys(mode);
    }

    fn report_modify_other_keys(&mut self) {
        self.term.report_modify_other_keys();
    }

    fn set_scp(&mut self, char_path: ScpCharPath, update_mode: ScpUpdateMode) {
        self.term.set_scp(char_path, update_mode);
    }
}

/// Feed PTY bytes through `ProgramStatus` + `TrackingHandler`, chunk-splitting
/// around `OSC 133` marks and `ESC c` resets so each mark captures the exact
/// cursor line at the moment the sequence arrived.
pub fn feed_tracked<T: EventListener>(
    term: &mut Term<T>,
    parser: &mut ansi::Processor,
    program_status: &mut crate::term::program_status::ProgramStatus,
    tracker: &mut PromptTracker,
    scrollback_limit: usize,
    bytes: &[u8],
) {
    let events = program_status.feed_with_shell_events(bytes);
    if events.is_empty() {
        let mut handler = TrackingHandler::new(term, tracker, scrollback_limit);
        parser.advance(&mut handler, bytes);
        if parser.sync_timeout().sync_timeout().is_none() {
            tracker.flush_deferred(term);
        }
        tracker.prune_evicted(term.grid().history_size());
        return;
    }

    let mut pos = 0usize;
    for event in events {
        let end = event.offset.min(bytes.len());
        if end > pos {
            let mut handler = TrackingHandler::new(term, tracker, scrollback_limit);
            parser.advance(&mut handler, &bytes[pos..end]);
            pos = end;
        }
        let in_sync = parser.sync_timeout().sync_timeout().is_some();
        if !in_sync {
            tracker.flush_deferred(term);
        }
        match event.kind {
            crate::term::program_status::ShellEventKind::Reset => {
                tracker.reset(term.screen_lines());
            }
            crate::term::program_status::ShellEventKind::Mark(mark) => {
                tracker.record_mark(term, mark, in_sync);
            }
        }
    }
    if pos < bytes.len() {
        let mut handler = TrackingHandler::new(term, tracker, scrollback_limit);
        parser.advance(&mut handler, &bytes[pos..]);
    }
    if parser.sync_timeout().sync_timeout().is_none() {
        tracker.flush_deferred(term);
    }
    tracker.prune_evicted(term.grid().history_size());
}

#[cfg(test)]
#[path = "../tests/term/prompts.rs"]
mod tests;
