use std::borrow::Cow;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};

use crate::highlight::StyledSpan;
use crate::layout::Rect;
use crate::render::CellMetrics;
use crate::render::quads::Quad;
use crate::term::color::{Theme, to_linear};
use crate::term::frame::{Cursor, CursorShapeKind, Frame, Row, Run};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_UNDO_OPS: usize = 512;
const MAX_UNDO_BYTES: usize = 2 * 1024 * 1024;
const MAX_COALESCE_BYTES: usize = 256;
pub const TAB_WIDTH: usize = 4;

/// Detected indentation convention for an open file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndentStyle {
    Tabs,
    Spaces(usize),
}

impl IndentStyle {
    fn detect(path: &Path, lines: &[String]) -> Self {
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && (name.eq_ignore_ascii_case("Makefile")
                || name.eq_ignore_ascii_case("GNUmakefile")
                || name.ends_with(".mk"))
        {
            return Self::Tabs;
        }
        let mut tab_lines = 0usize;
        let mut space_lines = 0usize;
        for line in lines.iter().take(200) {
            if line.starts_with('\t') {
                tab_lines += 1;
            } else if line.starts_with("  ") {
                space_lines += 1;
            }
        }
        if tab_lines > 0 && tab_lines >= space_lines {
            Self::Tabs
        } else {
            Self::Spaces(TAB_WIDTH)
        }
    }

    fn unit_str(self) -> &'static str {
        match self {
            Self::Tabs => "\t",
            Self::Spaces(2) => "  ",
            Self::Spaces(_) => "    ",
        }
    }
}

/// A character position in the editor buffer (`row` = line index, `col` = Unicode
/// scalar value offset within that line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub row: usize,
    pub col: usize,
}

impl Pos {
    pub const fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    Insert,
    Backspace,
    Delete,
    Other,
}

#[derive(Clone, Debug)]
struct EditOp {
    id: u64,
    start: Pos,
    old_end: Pos,
    new_end: Pos,
    deleted: String,
    inserted: String,
    before_cursor: Pos,
    before_anchor: Option<Pos>,
    after_cursor: Pos,
    after_anchor: Option<Pos>,
    kind: EditKind,
}

impl EditOp {
    fn mem_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.deleted.capacity() + self.inserted.capacity()
    }
}

/// Tiny, low-memory UTF-8 text editor used by the integrated editor panel.
pub struct Editor {
    pub path: PathBuf,
    pub lines: Vec<String>,
    /// Cursor line.
    pub cursor_row: usize,
    /// Cursor position within the line, in Unicode scalar values.
    pub cursor_col: usize,
    /// Anchor of the active selection, if any. When equal to the cursor, the
    /// selection is empty.
    pub selection_anchor: Option<Pos>,
    pub scroll_row: usize,
    pub scroll_col: usize,
    pub dirty: bool,
    /// Modification time of the file when it was last read or written.
    disk_modified: Option<SystemTime>,
    /// Increments whenever the buffer content changes.
    pub revision: u64,
    /// Set when the last content mutation touched more than a single line so
    /// the renderer knows it cannot reshape just the cursor row.
    pub last_edit_multiline: bool,
    pub highlight: Vec<Vec<StyledSpan>>,
    pub highlight_dirty: bool,
    pub indent_style: IndentStyle,
    undo_stack: VecDeque<EditOp>,
    redo_stack: Vec<EditOp>,
    undo_bytes: usize,
    next_op_id: u64,
    saved_state_id: Option<u64>,
    /// Prevents coalescing across explicit boundaries (cursor move, save, etc.).
    coalesce_broken: bool,
}

impl Editor {
    pub fn open(path: &Path) -> Result<Self> {
        let disk_modified = fs::metadata(path).and_then(|meta| meta.modified()).ok();
        let bytes = fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
        if bytes.len() > MAX_BYTES {
            bail!(
                "{} is too large for the built-in editor ({} bytes)",
                path.display(),
                bytes.len()
            );
        }
        if bytes.contains(&0) {
            bail!("{} looks like a binary file", path.display());
        }

        let text = String::from_utf8(bytes)
            .with_context(|| format!("{} is not valid UTF-8", path.display()))?;
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let indent_style = IndentStyle::detect(path, &lines);

        Ok(Self {
            path: path.to_path_buf(),
            lines,
            cursor_row: 0,
            cursor_col: 0,
            selection_anchor: None,
            scroll_row: 0,
            scroll_col: 0,
            dirty: false,
            disk_modified,
            revision: 0,
            last_edit_multiline: false,
            highlight: Vec::new(),
            highlight_dirty: true,
            indent_style,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            undo_bytes: 0,
            next_op_id: 1,
            saved_state_id: Some(0),
            coalesce_broken: true,
        })
    }

    pub fn save(&mut self) -> Result<()> {
        fs::write(&self.path, self.lines.join("\n"))
            .with_context(|| format!("failed to write {}", self.path.display()))?;
        self.saved_state_id = Some(self.current_state_id());
        self.dirty = false;
        self.coalesce_broken = true;
        self.disk_modified = fs::metadata(&self.path)
            .and_then(|meta| meta.modified())
            .ok();
        Ok(())
    }

    /// Whether the file changed on disk since it was opened or last saved.
    /// Callers use this to reload a clean buffer instead of showing stale text.
    pub fn disk_changed(&self) -> bool {
        fs::metadata(&self.path)
            .and_then(|meta| meta.modified())
            .ok()
            != self.disk_modified
    }

    pub fn cursor(&self) -> Pos {
        Pos::new(self.cursor_row, self.cursor_col)
    }

    /// Ordered `(start, end)` selection range, or `None` if nothing is selected.
    pub fn selection_range(&self) -> Option<(Pos, Pos)> {
        let anchor = self.selection_anchor?;
        let cursor = self.cursor();
        if anchor == cursor {
            None
        } else if anchor < cursor {
            Some((anchor, cursor))
        } else {
            Some((cursor, anchor))
        }
    }

    pub fn has_selection(&self) -> bool {
        self.selection_range().is_some()
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    pub fn select_all(&mut self) {
        self.coalesce_broken = true;
        let last_row = self.lines.len().saturating_sub(1);
        let last_col = char_len(&self.lines[last_row]);
        self.selection_anchor = Some(Pos::new(0, 0));
        self.cursor_row = last_row;
        self.cursor_col = last_col;
    }

    /// Select the word (or contiguous punctuation/whitespace run) under `(row, col)`.
    pub fn select_word_at(&mut self, row: usize, col: usize) {
        self.coalesce_broken = true;
        let row = row.min(self.lines.len().saturating_sub(1));
        let line = &self.lines[row];
        let len = char_len(line);
        if len == 0 {
            self.cursor_row = row;
            self.cursor_col = 0;
            self.selection_anchor = None;
            return;
        }
        let col = col.min(len.saturating_sub(1));
        let byte = byte_index(line, col);
        let Some(target_char) = line[byte..].chars().next() else {
            return;
        };
        let target_class = char_class(target_char);
        let left_len = line[..byte]
            .chars()
            .rev()
            .take_while(|ch| char_class(*ch) == target_class)
            .count();
        let right_len = line[byte..]
            .chars()
            .take_while(|ch| char_class(*ch) == target_class)
            .count();
        self.selection_anchor = Some(Pos::new(row, col - left_len));
        self.cursor_row = row;
        self.cursor_col = col + right_len;
    }

    /// Select the entire line `row`, including its trailing newline when not
    /// the last line.
    pub fn select_line(&mut self, row: usize) {
        self.coalesce_broken = true;
        let row = row.min(self.lines.len().saturating_sub(1));
        self.selection_anchor = Some(Pos::new(row, 0));
        if row + 1 < self.lines.len() {
            self.cursor_row = row + 1;
            self.cursor_col = 0;
        } else {
            self.cursor_row = row;
            self.cursor_col = char_len(&self.lines[row]);
        }
    }

    /// Extend (or start) a selection from the current anchor/cursor to `(row, col)`.
    pub fn extend_selection_to(&mut self, row: usize, col: usize) {
        self.coalesce_broken = true;
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(self.cursor());
        }
        self.cursor_row = row.min(self.lines.len().saturating_sub(1));
        self.cursor_col = col.min(char_len(&self.lines[self.cursor_row]));
    }

    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection_range()?;
        Some(self.extract_range(start, end))
    }

    #[cfg(test)]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[cfg(test)]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn char_to_byte(line: &str, char_index: usize) -> usize {
        byte_index(line, char_index)
    }

    pub fn insert_char(&mut self, character: char) {
        if character == '\n' {
            self.insert_newline();
            return;
        }
        let mut buf = [0u8; 4];
        let text = character.encode_utf8(&mut buf);
        let kind = if self.has_selection() || character == '\t' {
            EditKind::Other
        } else {
            EditKind::Insert
        };
        self.replace_selection_with(text, kind);
    }

    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }

        let text = if text.contains('\r') {
            Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
        } else {
            Cow::Borrowed(text)
        };

        let kind = if !self.has_selection() && !text.contains('\n') && text.chars().count() == 1 {
            EditKind::Insert
        } else {
            EditKind::Other
        };
        self.replace_selection_with(&text, kind);
    }

    pub fn insert_newline(&mut self) {
        // Preserve exact leading whitespace (tabs and/or spaces) from the
        // current line up to the insertion column.
        let insert_pos = self
            .selection_range()
            .map(|(start, _)| start)
            .unwrap_or_else(|| self.cursor());
        let line = &self.lines[insert_pos.row];
        let indent_prefix: String = line
            .chars()
            .take(insert_pos.col)
            .take_while(|ch| matches!(*ch, ' ' | '\t'))
            .collect();

        if indent_prefix.is_empty() {
            self.replace_selection_with("\n", EditKind::Other);
        } else {
            let mut text = String::with_capacity(1 + indent_prefix.len());
            text.push('\n');
            text.push_str(&indent_prefix);
            self.replace_selection_with(&text, EditKind::Other);
        }
    }

    /// Replace an explicit range with `replacement` as a single undoable step,
    /// returning the end position of the inserted text.
    pub fn replace_range(&mut self, start: Pos, end: Pos, replacement: &str) -> Pos {
        let normalized = if replacement.contains('\r') {
            Cow::Owned(replacement.replace("\r\n", "\n").replace('\r', "\n"))
        } else {
            Cow::Borrowed(replacement)
        };
        self.record_edit(start, end, &normalized, EditKind::Other, None);
        self.cursor()
    }

    /// Replace every non-overlapping occurrence of `query` in the buffer with
    /// `replacement` as a single atomic undo step. Returns the number of
    /// replacements made.
    pub fn replace_all(&mut self, query: &str, replacement: &str, case_sensitive: bool) -> usize {
        if query.is_empty() {
            return 0;
        }
        let normalized_repl = if replacement.contains('\r') {
            Cow::Owned(replacement.replace("\r\n", "\n").replace('\r', "\n"))
        } else {
            Cow::Borrowed(replacement)
        };

        let mut total_replaced = 0usize;
        let mut first_row: Option<usize> = None;
        let mut last_row: usize = 0;
        let mut updated_rows: Vec<(usize, String)> = Vec::new();

        for (row, line) in self.lines.iter().enumerate() {
            let hits = crate::ide_search::find_in_line(line, query, case_sensitive);
            if hits.is_empty() {
                continue;
            }
            let mut rebuilt = String::with_capacity(line.len());
            let mut prev_col = 0usize;
            for (col_start, col_end) in &hits {
                let b0 = Self::char_to_byte(line, prev_col);
                let b1 = Self::char_to_byte(line, *col_start);
                rebuilt.push_str(&line[b0..b1]);
                rebuilt.push_str(&normalized_repl);
                prev_col = *col_end;
                total_replaced += 1;
            }
            let tail_byte = Self::char_to_byte(line, prev_col);
            rebuilt.push_str(&line[tail_byte..]);

            if first_row.is_none() {
                first_row = Some(row);
            }
            last_row = row;
            updated_rows.push((row, rebuilt));
        }

        let Some(first_row) = first_row else {
            return 0;
        };

        let mut block = String::new();
        let mut updated_iter = updated_rows.into_iter().peekable();
        for (offset, orig_line) in self.lines[first_row..=last_row].iter().enumerate() {
            let row = first_row + offset;
            if row > first_row {
                block.push('\n');
            }
            if updated_iter.peek().is_some_and(|(r, _)| *r == row) {
                let (_, new_line) = updated_iter.next().unwrap();
                block.push_str(&new_line);
            } else {
                block.push_str(orig_line);
            }
        }

        let range_start = Pos::new(first_row, 0);
        let range_end = Pos::new(last_row, char_len(&self.lines[last_row]));
        let after_cursor = Pos::new(first_row, 0);
        self.record_edit_with_selection(
            range_start,
            range_end,
            &block,
            EditKind::Other,
            after_cursor,
            None,
        );
        total_replaced
    }

    /// Delete the current selection, returning `true` if anything was deleted.
    pub fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_range() else {
            return false;
        };
        self.record_edit(start, end, "", EditKind::Other, None);
        true
    }

    /// Cut the current selection and return the removed text.
    pub fn cut_selection(&mut self) -> Option<String> {
        let text = self.selected_text()?;
        self.delete_selection();
        Some(text)
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        let end = self.cursor();
        let start = if end.col > 0 {
            Pos::new(end.row, end.col - 1)
        } else if end.row > 0 {
            Pos::new(end.row - 1, char_len(&self.lines[end.row - 1]))
        } else {
            return;
        };
        let kind = if start.row == end.row {
            EditKind::Backspace
        } else {
            EditKind::Other
        };
        self.record_edit(start, end, "", kind, None);
    }

    pub fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        let start = self.cursor();
        let line_len = char_len(&self.lines[start.row]);
        let end = if start.col < line_len {
            Pos::new(start.row, start.col + 1)
        } else if start.row + 1 < self.lines.len() {
            Pos::new(start.row + 1, 0)
        } else {
            return;
        };
        let kind = if start.row == end.row {
            EditKind::Delete
        } else {
            EditKind::Other
        };
        self.record_edit(start, end, "", kind, None);
    }

    pub fn delete_word_backward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let end = self.cursor();
        let start = self.word_left_pos(end);
        if start < end {
            self.record_edit(start, end, "", EditKind::Other, None);
        }
    }

    pub fn delete_word_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let start = self.cursor();
        let end = self.word_right_pos(start);
        if start < end {
            self.record_edit(start, end, "", EditKind::Other, None);
        }
    }

    pub fn delete_to_line_start(&mut self) {
        if self.delete_selection() {
            return;
        }
        let end = self.cursor();
        if end.col == 0 {
            if end.row > 0 {
                let start = Pos::new(end.row - 1, char_len(&self.lines[end.row - 1]));
                self.record_edit(start, end, "", EditKind::Other, None);
            }
            return;
        }
        let start = Pos::new(end.row, 0);
        self.record_edit(start, end, "", EditKind::Other, None);
    }

    /// Indent the selected lines (when spanning multiple lines), or insert
    /// one indent unit (`\t` or spaces matching `self.indent_style`).
    pub fn indent(&mut self) {
        let unit = self.indent_style.unit_str();
        let unit_chars = unit.chars().count();
        if let Some((start, end)) = self.selection_range()
            && start.row != end.row
        {
            let first_row = start.row;
            let last_row = if end.col == 0 && end.row > start.row {
                end.row - 1
            } else {
                end.row
            };
            let range_start = Pos::new(first_row, 0);
            let range_end = Pos::new(last_row, char_len(&self.lines[last_row]));

            let mut replacement = String::new();
            for (offset, line) in self.lines[first_row..=last_row].iter().enumerate() {
                if offset > 0 {
                    replacement.push('\n');
                }
                replacement.push_str(unit);
                replacement.push_str(line);
            }

            let before_cursor = self.cursor();
            let before_anchor = self.selection_anchor;
            let shift_pos = |pos: Pos| -> Pos {
                if pos.row >= first_row && pos.row <= last_row {
                    Pos::new(pos.row, pos.col + unit_chars)
                } else {
                    pos
                }
            };
            let after_cursor = shift_pos(before_cursor);
            let after_anchor = before_anchor.map(shift_pos);
            self.record_edit_with_selection(
                range_start,
                range_end,
                &replacement,
                EditKind::Other,
                after_cursor,
                after_anchor,
            );
            return;
        }
        self.replace_selection_with(unit, EditKind::Other);
    }

    /// Unindent the current line or all selected lines by one leading `\t` or
    /// up to `TAB_WIDTH` leading spaces.
    pub fn unindent(&mut self) {
        let (first_row, last_row) = if let Some((start, end)) = self.selection_range() {
            let last = if end.col == 0 && end.row > start.row {
                end.row - 1
            } else {
                end.row
            };
            (start.row, last)
        } else {
            (self.cursor_row, self.cursor_row)
        };

        let mut removed_any = false;
        let mut removed_counts = Vec::with_capacity(last_row - first_row + 1);
        for line in &self.lines[first_row..=last_row] {
            let count = if line.starts_with('\t') {
                1
            } else {
                line.bytes()
                    .take(TAB_WIDTH)
                    .take_while(|byte| *byte == b' ')
                    .count()
            };
            if count > 0 {
                removed_any = true;
            }
            removed_counts.push(count);
        }
        if !removed_any {
            return;
        }

        let range_start = Pos::new(first_row, 0);
        let range_end = Pos::new(last_row, char_len(&self.lines[last_row]));
        let mut replacement = String::new();
        for (offset, row) in (first_row..=last_row).enumerate() {
            if offset > 0 {
                replacement.push('\n');
            }
            replacement.push_str(&self.lines[row][removed_counts[offset]..]);
        }

        let shift_pos = |pos: Pos| -> Pos {
            if pos.row >= first_row && pos.row <= last_row {
                let removed = removed_counts[pos.row - first_row];
                Pos::new(pos.row, pos.col.saturating_sub(removed))
            } else {
                pos
            }
        };
        let after_cursor = shift_pos(self.cursor());
        let after_anchor = self.selection_anchor.map(shift_pos);
        self.record_edit_with_selection(
            range_start,
            range_end,
            &replacement,
            EditKind::Other,
            after_cursor,
            after_anchor,
        );
    }

    /// Undo the last edit operation. Returns `true` if the buffer changed.
    pub fn undo(&mut self) -> bool {
        let Some(op) = self.undo_stack.pop_back() else {
            return false;
        };
        self.undo_bytes = self.undo_bytes.saturating_sub(op.mem_bytes());
        let multiline = op.start.row != op.new_end.row || op.start.row != op.old_end.row;
        self.apply_replace(op.start, op.new_end, &op.deleted);
        self.cursor_row = op.before_cursor.row;
        self.cursor_col = op.before_cursor.col;
        self.selection_anchor = op.before_anchor;
        self.redo_stack.push(op);
        self.coalesce_broken = true;
        self.mark_content_changed(multiline);
        true
    }

    /// Redo the last undone edit operation. Returns `true` if the buffer changed.
    pub fn redo(&mut self) -> bool {
        let Some(op) = self.redo_stack.pop() else {
            return false;
        };
        let multiline = op.start.row != op.old_end.row || op.start.row != op.new_end.row;
        self.apply_replace(op.start, op.old_end, &op.inserted);
        self.cursor_row = op.after_cursor.row;
        self.cursor_col = op.after_cursor.col;
        self.selection_anchor = op.after_anchor;
        self.undo_bytes = self.undo_bytes.saturating_add(op.mem_bytes());
        self.undo_stack.push_back(op);
        self.evict_undo_if_needed();
        self.coalesce_broken = true;
        self.mark_content_changed(multiline);
        true
    }

    pub fn move_left_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        if !extend && let Some((start, _)) = self.selection_range() {
            self.cursor_row = start.row;
            self.cursor_col = start.col;
            self.selection_anchor = None;
            return;
        }
        self.prepare_move(extend);
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.cursor_col = char_len(&self.lines[self.cursor_row]);
        }
    }

    #[cfg(test)]
    pub fn move_right(&mut self) {
        self.move_right_selecting(false);
    }

    pub fn move_right_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        if !extend && let Some((_, end)) = self.selection_range() {
            self.cursor_row = end.row;
            self.cursor_col = end.col;
            self.selection_anchor = None;
            return;
        }
        self.prepare_move(extend);
        if self.cursor_col < char_len(&self.lines[self.cursor_row]) {
            self.cursor_col += 1;
        } else if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.cursor_col = 0;
        }
    }

    pub fn move_word_left_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        let pos = self.word_left_pos(self.cursor());
        self.cursor_row = pos.row;
        self.cursor_col = pos.col;
    }

    pub fn move_word_right_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        let pos = self.word_right_pos(self.cursor());
        self.cursor_row = pos.row;
        self.cursor_col = pos.col;
    }

    pub fn move_up_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.cursor_col = self.cursor_col.min(char_len(&self.lines[self.cursor_row]));
        }
    }

    #[cfg(test)]
    pub fn move_down(&mut self) {
        self.move_down_selecting(false);
    }

    pub fn move_down_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.cursor_col = self.cursor_col.min(char_len(&self.lines[self.cursor_row]));
        }
    }

    pub fn move_home_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        let first_non_ws = self.lines[self.cursor_row]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .count();
        if self.cursor_col != first_non_ws && first_non_ws < char_len(&self.lines[self.cursor_row])
        {
            self.cursor_col = first_non_ws;
        } else {
            self.cursor_col = 0;
        }
    }

    #[cfg(test)]
    pub fn move_end(&mut self) {
        self.move_end_selecting(false);
    }

    pub fn move_end_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        self.cursor_col = char_len(&self.lines[self.cursor_row]);
    }

    pub fn move_doc_start_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        self.cursor_row = 0;
        self.cursor_col = 0;
    }

    pub fn move_doc_end_selecting(&mut self, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        self.cursor_row = self.lines.len().saturating_sub(1);
        self.cursor_col = char_len(&self.lines[self.cursor_row]);
    }

    pub fn page_up_selecting(&mut self, rows: usize, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        self.cursor_row = self.cursor_row.saturating_sub(rows.max(1));
        self.cursor_col = self.cursor_col.min(char_len(&self.lines[self.cursor_row]));
    }

    pub fn page_down_selecting(&mut self, rows: usize, extend: bool) {
        self.coalesce_broken = true;
        self.prepare_move(extend);
        self.cursor_row = (self.cursor_row + rows.max(1)).min(self.lines.len().saturating_sub(1));
        self.cursor_col = self.cursor_col.min(char_len(&self.lines[self.cursor_row]));
    }

    pub fn set_cursor(&mut self, row: usize, col: usize) {
        self.coalesce_broken = true;
        self.selection_anchor = None;
        self.cursor_row = row.min(self.lines.len().saturating_sub(1));
        self.cursor_col = col.min(char_len(&self.lines[self.cursor_row]));
    }

    /// Move the cursor to a 1-based line and optional 1-based column.
    pub fn goto_line_col(&mut self, line_1based: usize, col_1based: Option<usize>) {
        let row = line_1based.saturating_sub(1);
        let col = col_1based.unwrap_or(1).saturating_sub(1);
        self.set_cursor(row, col);
    }

    /// Scroll vertically so `row` appears near the upper third of the viewport.
    pub fn center_on_row(&mut self, row: usize, visible_rows: usize) {
        let visible_rows = visible_rows.max(1);
        let target_row = row.min(self.lines.len().saturating_sub(1));
        let max_scroll = self.lines.len().saturating_sub(visible_rows);
        self.scroll_row = target_row.saturating_sub(visible_rows / 3).min(max_scroll);
    }

    /// Visual column width of a line with `\t` expanded to `TAB_WIDTH` stops.
    pub fn line_visual_len(line: &str) -> usize {
        Self::col_to_visual(line, usize::MAX)
    }

    /// Convert a 0-based character column in `line` to a 0-based visual column.
    pub fn col_to_visual(line: &str, char_col: usize) -> usize {
        let mut vcol = 0usize;
        for (idx, ch) in line.chars().enumerate() {
            if idx >= char_col {
                break;
            }
            if ch == '\t' {
                vcol += TAB_WIDTH - (vcol % TAB_WIDTH);
            } else {
                vcol += 1;
            }
        }
        vcol
    }

    /// Convert a 0-based visual column on `row` to the nearest 0-based char column.
    pub fn visual_to_col(&self, row: usize, target_vcol: usize) -> usize {
        let Some(line) = self.lines.get(row) else {
            return 0;
        };
        let mut vcol = 0usize;
        for (idx, ch) in line.chars().enumerate() {
            let width = if ch == '\t' {
                TAB_WIDTH - (vcol % TAB_WIDTH)
            } else {
                1
            };
            if target_vcol < vcol + width {
                // Snap past the tab if clicking in the second half of its visual span.
                return if ch == '\t' && target_vcol >= vcol + width.div_ceil(2) {
                    idx + 1
                } else {
                    idx
                };
            }
            vcol += width;
        }
        char_len(line)
    }

    /// Convert a 0-based visual column on `row` to an exact character index
    /// (returns `None` when past line end or over a tab cell).
    pub fn visual_to_exact_col(&self, row: usize, target_vcol: usize) -> Option<usize> {
        let line = self.lines.get(row)?;
        let mut vcol = 0usize;
        for (idx, ch) in line.chars().enumerate() {
            let width = if ch == '\t' {
                TAB_WIDTH - (vcol % TAB_WIDTH)
            } else {
                1
            };
            if target_vcol < vcol + width {
                return (ch != '\t').then_some(idx);
            }
            vcol += width;
        }
        None
    }

    /// Visual column of `(row, char_col)`.
    pub fn line_col_to_visual(&self, row: usize, char_col: usize) -> usize {
        self.lines
            .get(row)
            .map_or(0, |line| Self::col_to_visual(line, char_col))
    }

    /// Visual column of the active cursor.
    pub fn cursor_visual_col(&self) -> usize {
        self.line_col_to_visual(self.cursor_row, self.cursor_col)
    }

    /// Adjust the scroll offsets so the cursor is visible.
    pub fn ensure_visible(&mut self, rows: usize, cols: usize) {
        if rows == 0 || cols == 0 {
            return;
        }

        if self.cursor_row < self.scroll_row {
            self.scroll_row = self.cursor_row;
        } else if self.cursor_row >= self.scroll_row + rows {
            self.scroll_row = self.cursor_row + 1 - rows;
        }

        let vis_col = self.cursor_visual_col();
        if vis_col < self.scroll_col {
            self.scroll_col = vis_col;
        } else if vis_col >= self.scroll_col + cols {
            self.scroll_col = vis_col + 1 - cols;
        }
    }

    // ------------------------------------------------------------------
    // Internals
    // ------------------------------------------------------------------

    fn current_state_id(&self) -> u64 {
        self.undo_stack.back().map_or(0, |op| op.id)
    }

    fn prepare_move(&mut self, extend: bool) {
        if extend {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor());
            }
        } else {
            self.selection_anchor = None;
        }
    }

    fn mark_content_changed(&mut self, multiline: bool) {
        self.dirty = self.saved_state_id != Some(self.current_state_id());
        self.revision = self.revision.wrapping_add(1);
        self.last_edit_multiline = multiline;
        self.highlight_dirty = true;
    }

    fn replace_selection_with(&mut self, text: &str, kind: EditKind) {
        let (start, end) = self
            .selection_range()
            .unwrap_or_else(|| (self.cursor(), self.cursor()));
        self.record_edit(start, end, text, kind, None);
    }

    fn record_edit(
        &mut self,
        start: Pos,
        end: Pos,
        inserted: &str,
        kind: EditKind,
        after_anchor: Option<Pos>,
    ) {
        let before_cursor = self.cursor();
        let before_anchor = self.selection_anchor;
        let deleted = self.extract_range(start, end);
        let new_end = self.apply_replace(start, end, inserted);
        self.cursor_row = new_end.row;
        self.cursor_col = new_end.col;
        self.selection_anchor = after_anchor;

        let multiline = start.row != end.row || start.row != new_end.row;
        let id = self.alloc_op_id();
        self.push_undo_op(EditOp {
            id,
            start,
            old_end: end,
            new_end,
            deleted,
            inserted: inserted.to_owned(),
            before_cursor,
            before_anchor,
            after_cursor: new_end,
            after_anchor,
            kind,
        });
        self.mark_content_changed(multiline);
    }

    fn record_edit_with_selection(
        &mut self,
        start: Pos,
        end: Pos,
        inserted: &str,
        kind: EditKind,
        after_cursor: Pos,
        after_anchor: Option<Pos>,
    ) {
        let before_cursor = self.cursor();
        let before_anchor = self.selection_anchor;
        let deleted = self.extract_range(start, end);
        let new_end = self.apply_replace(start, end, inserted);
        self.cursor_row = after_cursor.row.min(self.lines.len().saturating_sub(1));
        self.cursor_col = after_cursor.col.min(char_len(&self.lines[self.cursor_row]));
        self.selection_anchor = after_anchor;

        let multiline = start.row != end.row || start.row != new_end.row;
        let id = self.alloc_op_id();
        self.push_undo_op(EditOp {
            id,
            start,
            old_end: end,
            new_end,
            deleted,
            inserted: inserted.to_owned(),
            before_cursor,
            before_anchor,
            after_cursor: self.cursor(),
            after_anchor: self.selection_anchor,
            kind,
        });
        self.mark_content_changed(multiline);
    }

    fn alloc_op_id(&mut self) -> u64 {
        let id = self.next_op_id;
        self.next_op_id = self.next_op_id.wrapping_add(1).max(1);
        id
    }

    fn push_undo_op(&mut self, op: EditOp) {
        if !self.redo_stack.is_empty() {
            if let Some(saved) = self.saved_state_id
                && self.redo_stack.iter().any(|redo| redo.id == saved)
            {
                self.saved_state_id = None;
            }
            self.redo_stack.clear();
        }

        if !self.coalesce_broken && self.try_coalesce(&op) {
            return;
        }
        self.coalesce_broken = false;

        self.undo_bytes = self.undo_bytes.saturating_add(op.mem_bytes());
        self.undo_stack.push_back(op);
        self.evict_undo_if_needed();
    }

    fn try_coalesce(&mut self, next: &EditOp) -> bool {
        let Some(last) = self.undo_stack.back_mut() else {
            return false;
        };
        if last.kind != next.kind {
            return false;
        }
        // Never merge across a saved state boundary so Undo can return to the
        // exact saved snapshot.
        if self.saved_state_id == Some(last.id) {
            return false;
        }

        let old_bytes = last.mem_bytes();
        match next.kind {
            EditKind::Insert => {
                if !last.deleted.is_empty()
                    || !next.deleted.is_empty()
                    || last.new_end != next.start
                    || last.inserted.len() + next.inserted.len() > MAX_COALESCE_BYTES
                {
                    return false;
                }
                // Break undo groups when transitioning from non-whitespace to
                // whitespace so Cmd+Z undoes word-by-word.
                let last_ws = last
                    .inserted
                    .chars()
                    .last()
                    .is_some_and(char::is_whitespace);
                let next_ws = next
                    .inserted
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace);
                if !last_ws && next_ws {
                    return false;
                }
                last.inserted.push_str(&next.inserted);
                last.new_end = next.new_end;
                last.after_cursor = next.after_cursor;
                last.after_anchor = next.after_anchor;
                last.id = next.id;
            }
            EditKind::Backspace => {
                if !last.inserted.is_empty()
                    || !next.inserted.is_empty()
                    || next.old_end != last.start
                    || last.deleted.len() + next.deleted.len() > MAX_COALESCE_BYTES
                {
                    return false;
                }
                last.deleted.insert_str(0, &next.deleted);
                last.start = next.start;
                last.new_end = next.new_end;
                last.after_cursor = next.after_cursor;
                last.after_anchor = next.after_anchor;
                last.id = next.id;
            }
            EditKind::Delete => {
                if !last.inserted.is_empty()
                    || !next.inserted.is_empty()
                    || next.start != last.start
                    || last.deleted.len() + next.deleted.len() > MAX_COALESCE_BYTES
                {
                    return false;
                }
                last.deleted.push_str(&next.deleted);
                last.old_end.col += next.old_end.col - next.start.col;
                last.after_cursor = next.after_cursor;
                last.after_anchor = next.after_anchor;
                last.id = next.id;
            }
            EditKind::Other => return false,
        }

        let new_bytes = last.mem_bytes();
        self.undo_bytes = self
            .undo_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        true
    }

    fn evict_undo_if_needed(&mut self) {
        while self.undo_stack.len() > MAX_UNDO_OPS
            || (self.undo_stack.len() > 1 && self.undo_bytes > MAX_UNDO_BYTES)
        {
            if let Some(evicted) = self.undo_stack.pop_front() {
                self.undo_bytes = self.undo_bytes.saturating_sub(evicted.mem_bytes());
                if self.saved_state_id == Some(evicted.id) || self.saved_state_id == Some(0) {
                    self.saved_state_id = None;
                }
            }
        }
    }

    fn extract_range(&self, start: Pos, end: Pos) -> String {
        if start >= end {
            return String::new();
        }
        if start.row == end.row {
            let line = &self.lines[start.row];
            let s = byte_index(line, start.col);
            let e = byte_index(line, end.col);
            return line[s..e].to_owned();
        }

        let start_line = &self.lines[start.row];
        let s = byte_index(start_line, start.col);
        let end_line = &self.lines[end.row];
        let e = byte_index(end_line, end.col);

        let mut capacity = (start_line.len() - s) + e + (end.row - start.row);
        for line in &self.lines[(start.row + 1)..end.row] {
            capacity += line.len();
        }

        let mut out = String::with_capacity(capacity);
        out.push_str(&start_line[s..]);
        for line in &self.lines[(start.row + 1)..end.row] {
            out.push('\n');
            out.push_str(line);
        }
        out.push('\n');
        out.push_str(&end_line[..e]);
        out
    }

    /// Replace `[start, end)` with `replacement` and return the end position
    /// of the inserted text.
    fn apply_replace(&mut self, start: Pos, end: Pos, replacement: &str) -> Pos {
        let old_removed_lines = end.row - start.row;

        // 1. Delete [start, end)
        if start < end {
            if start.row == end.row {
                let s = byte_index(&self.lines[start.row], start.col);
                let e = byte_index(&self.lines[start.row], end.col);
                self.lines[start.row].replace_range(s..e, "");
            } else {
                let s = byte_index(&self.lines[start.row], start.col);
                let e = byte_index(&self.lines[end.row], end.col);
                let tail = self.lines[end.row][e..].to_owned();
                self.lines[start.row].truncate(s);
                self.lines[start.row].push_str(&tail);
                self.lines.drain((start.row + 1)..=end.row);
            }
        }

        // 2. Insert replacement at start
        let new_end = if replacement.is_empty() {
            start
        } else {
            let byte = byte_index(&self.lines[start.row], start.col);
            if let Some((first, rest)) = replacement.split_once('\n') {
                let tail = self.lines[start.row].split_off(byte);
                self.lines[start.row].push_str(first);
                let mut inserted: Vec<String> = rest.split('\n').map(str::to_owned).collect();
                let end_col = inserted.last().map_or(0, |line| char_len(line));
                let end_row = start.row + inserted.len();
                if let Some(last) = inserted.last_mut() {
                    last.push_str(&tail);
                }
                self.lines
                    .splice((start.row + 1)..(start.row + 1), inserted);
                Pos::new(end_row, end_col)
            } else {
                self.lines[start.row].insert_str(byte, replacement);
                Pos::new(start.row, start.col + char_len(replacement))
            }
        };

        // Keep cached syntax-highlight lines aligned with line insertions and
        // deletions, and invalidate the directly modified line(s) so newly
        // typed text is never clipped by stale byte ranges.
        if !self.highlight.is_empty() && start.row < self.highlight.len() {
            let new_added_lines = new_end.row - start.row;
            if old_removed_lines > 0 {
                let drain_end = (start.row + 1 + old_removed_lines).min(self.highlight.len());
                if start.row + 1 < drain_end {
                    self.highlight.drain((start.row + 1)..drain_end);
                }
            }
            self.highlight[start.row].clear();
            if new_added_lines > 0 {
                let insert_at = (start.row + 1).min(self.highlight.len());
                self.highlight.splice(
                    insert_at..insert_at,
                    (0..new_added_lines).map(|_| Vec::new()),
                );
            }
        }

        new_end
    }

    fn word_left_pos(&self, pos: Pos) -> Pos {
        if pos.col == 0 {
            return if pos.row > 0 {
                Pos::new(pos.row - 1, char_len(&self.lines[pos.row - 1]))
            } else {
                pos
            };
        }
        let line = &self.lines[pos.row];
        let byte = byte_index(line, pos.col);
        let mut iter = line[..byte].chars().rev().peekable();
        let mut moved = 0usize;
        while iter.peek().is_some_and(|ch| ch.is_whitespace()) {
            iter.next();
            moved += 1;
        }
        if let Some(&first) = iter.peek() {
            let class = char_class(first);
            while iter.peek().is_some_and(|ch| char_class(*ch) == class) {
                iter.next();
                moved += 1;
            }
        }
        Pos::new(pos.row, pos.col.saturating_sub(moved))
    }

    fn word_right_pos(&self, pos: Pos) -> Pos {
        let line = &self.lines[pos.row];
        let len = char_len(line);
        if pos.col >= len {
            return if pos.row + 1 < self.lines.len() {
                Pos::new(pos.row + 1, 0)
            } else {
                pos
            };
        }
        let byte = byte_index(line, pos.col);
        let mut iter = line[byte..].chars().peekable();
        let mut moved = 0usize;
        while iter.peek().is_some_and(|ch| ch.is_whitespace()) {
            iter.next();
            moved += 1;
        }
        if let Some(&first) = iter.peek() {
            let class = char_class(first);
            while iter.peek().is_some_and(|ch| char_class(*ch) == class) {
                iter.next();
                moved += 1;
            }
        }
        Pos::new(pos.row, (pos.col + moved).min(len))
    }

    /// Number of digits needed for the line-number gutter (minimum 3).
    pub fn gutter_digits(&self) -> usize {
        (self.lines.len().max(1).ilog10() as usize + 1).max(3)
    }

    /// Build the line-number gutter frame for this editor.
    pub fn build_gutter_frame(
        &self,
        gutter: Rect,
        digits: usize,
        metrics: CellMetrics,
        theme: &Theme,
    ) -> Frame {
        let rows = (gutter.height / metrics.height).floor().max(1.0) as usize;
        let total_lines = self.lines.len();
        let mut frame_rows = Vec::with_capacity(rows);

        for index in 0..rows {
            let mut row = Row::default();
            let line_index = self.scroll_row + index;
            if line_index < total_lines {
                let text = format!("{:>width$}", line_index + 1, width = digits);
                let color = if line_index == self.cursor_row {
                    theme.foreground
                } else {
                    theme.sidebar_text_dim
                };
                row.runs.push(Run::plain(0..text.len(), color));
                row.text = text;
            }
            frame_rows.push(row);
        }

        Frame {
            rows: frame_rows,
            cols: digits,
            cursor: None,
            background: theme.background,
        }
    }

    /// Beam cursor position relative to the visible viewport, if inside bounds.
    pub fn cursor_in_viewport(&self, rows: usize, cols: usize) -> Option<Cursor> {
        let vis_col = self.cursor_visual_col();
        if self.cursor_row >= self.scroll_row
            && self.cursor_row < self.scroll_row + rows
            && vis_col >= self.scroll_col
            && vis_col < self.scroll_col + cols
        {
            Some(Cursor {
                row: self.cursor_row - self.scroll_row,
                col: vis_col - self.scroll_col,
                shape: CursorShapeKind::Beam,
            })
        } else {
            None
        }
    }

    /// Build the syntax-highlighted editor text frame for `text` area,
    /// visually expanding real `\t` characters to `TAB_WIDTH` column stops so
    /// `TextPipeline` stays on its aligned cell grid without mutating the buffer.
    pub fn build_frame(
        &self,
        text_rect: Rect,
        metrics: CellMetrics,
        theme: &Theme,
        show_cursor: bool,
    ) -> Frame {
        let cols = (text_rect.width / metrics.width).floor().max(1.0) as usize;
        let rows = (text_rect.height / metrics.height).floor().max(1.0) as usize;

        let mut frame_rows = Vec::with_capacity(rows);
        for index in 0..rows {
            let mut row = Row::default();
            let line_index = self.scroll_row + index;
            if let Some(line) = self.lines.get(line_index) {
                let spans = self
                    .highlight
                    .get(line_index)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let mut span_idx = 0usize;
                let mut vcol = 0usize;
                let mut emitted_cols = 0usize;

                for (byte_pos, ch) in line.char_indices() {
                    while span_idx < spans.len() && spans[span_idx].range.end <= byte_pos {
                        span_idx += 1;
                    }
                    let color = if span_idx < spans.len()
                        && spans[span_idx].range.start <= byte_pos
                        && byte_pos < spans[span_idx].range.end
                    {
                        spans[span_idx].color
                    } else {
                        theme.foreground
                    };

                    if ch == '\t' {
                        let tab_w = TAB_WIDTH - (vcol % TAB_WIDTH);
                        for _ in 0..tab_w {
                            if vcol >= self.scroll_col && emitted_cols < cols {
                                push_editor_char(&mut row, ' ', color);
                                emitted_cols += 1;
                            }
                            vcol += 1;
                        }
                    } else {
                        if vcol >= self.scroll_col && emitted_cols < cols {
                            push_editor_char(&mut row, ch, color);
                            emitted_cols += 1;
                        }
                        vcol += 1;
                    }
                    if emitted_cols >= cols {
                        break;
                    }
                }
            }
            frame_rows.push(row);
        }

        let cursor = if show_cursor {
            self.cursor_in_viewport(rows, cols)
        } else {
            None
        };

        Frame {
            rows: frame_rows,
            cols,
            cursor,
            background: theme.background,
        }
    }

    /// Reload buffer contents from disk (used when an agent modifies a clean open file).
    pub fn reload_from_disk(&mut self) -> Result<()> {
        let fresh = Self::open(&self.path)?;
        self.lines = fresh.lines;
        self.indent_style = fresh.indent_style;
        self.disk_modified = fresh.disk_modified;
        self.dirty = false;
        self.selection_anchor = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.undo_bytes = 0;
        self.saved_state_id = None;
        self.coalesce_broken = true;
        self.cursor_row = self.cursor_row.min(self.lines.len().saturating_sub(1));
        let max_col = self.lines.get(self.cursor_row).map_or(0, |l| char_len(l));
        self.cursor_col = self.cursor_col.min(max_col);
        self.scroll_row = self.scroll_row.min(self.lines.len().saturating_sub(1));
        self.highlight.clear();
        self.highlight_dirty = true;
        self.last_edit_multiline = true;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    /// Toggle a line-comment prefix (e.g. `"//"`, `"#"`, `"--"`) on the current
    /// line or every line touched by the selection.
    pub fn toggle_line_comment(&mut self, prefix: &str) {
        let (first_row, last_row) = match self.selection_range() {
            Some((start, end)) => {
                let last = if end.col == 0 && end.row > start.row {
                    end.row - 1
                } else {
                    end.row
                };
                (start.row, last)
            }
            None => (self.cursor_row, self.cursor_row),
        };
        let all_commented = (first_row..=last_row)
            .filter(|&r| !self.lines[r].trim().is_empty())
            .all(|r| self.lines[r].trim_start().starts_with(prefix));

        let mut replacement = String::new();
        let mut cursor_delta = 0isize;
        let prefix_with_space = format!("{prefix} ");
        for (offset, row) in (first_row..=last_row).enumerate() {
            if offset > 0 {
                replacement.push('\n');
            }
            let line = &self.lines[row];
            let indent = line.len() - line.trim_start().len();
            if all_commented {
                let rest = &line[indent..];
                if let Some(stripped) = rest.strip_prefix(&prefix_with_space) {
                    replacement.push_str(&line[..indent]);
                    replacement.push_str(stripped);
                    if row == self.cursor_row {
                        cursor_delta = -(prefix_with_space.chars().count() as isize);
                    }
                } else if let Some(stripped) = rest.strip_prefix(prefix) {
                    replacement.push_str(&line[..indent]);
                    replacement.push_str(stripped);
                    if row == self.cursor_row {
                        cursor_delta = -(prefix.chars().count() as isize);
                    }
                } else {
                    replacement.push_str(line);
                }
            } else if line.trim().is_empty() {
                replacement.push_str(line);
            } else {
                replacement.push_str(&line[..indent]);
                replacement.push_str(&prefix_with_space);
                replacement.push_str(&line[indent..]);
                if row == self.cursor_row {
                    cursor_delta = prefix_with_space.chars().count() as isize;
                }
            }
        }

        let range_start = Pos::new(first_row, 0);
        let range_end = Pos::new(last_row, char_len(&self.lines[last_row]));
        let after_col = (self.cursor_col as isize + cursor_delta).max(0) as usize;
        let after_cursor = Pos::new(self.cursor_row, after_col);
        self.record_edit_with_selection(
            range_start,
            range_end,
            &replacement,
            EditKind::Other,
            after_cursor,
            None,
        );
    }

    /// Duplicate the active line (or selected lines) directly underneath.
    pub fn duplicate_line(&mut self) {
        let (first_row, last_row) = match self.selection_range() {
            Some((start, end)) => (start.row, end.row),
            None => (self.cursor_row, self.cursor_row),
        };
        let mut block = String::new();
        for line in &self.lines[first_row..=last_row] {
            block.push('\n');
            block.push_str(line);
        }
        let insert_at = Pos::new(last_row, char_len(&self.lines[last_row]));
        let count = last_row - first_row + 1;
        let after_cursor = Pos::new(self.cursor_row + count, self.cursor_col);
        self.record_edit_with_selection(
            insert_at,
            insert_at,
            &block,
            EditKind::Other,
            after_cursor,
            None,
        );
    }

    /// Swap the current line (or selected line block) up by one line (`Alt+Up`).
    pub fn move_lines_up(&mut self) {
        let (first_row, last_row) = match self.selection_range() {
            Some((start, end)) => (start.row, end.row),
            None => (self.cursor_row, self.cursor_row),
        };
        if first_row == 0 {
            return;
        }
        let prev = first_row - 1;
        let mut replacement = String::new();
        for line in &self.lines[first_row..=last_row] {
            replacement.push_str(line);
            replacement.push('\n');
        }
        replacement.push_str(&self.lines[prev]);
        let start = Pos::new(prev, 0);
        let end = Pos::new(last_row, char_len(&self.lines[last_row]));
        let after_cursor = Pos::new(self.cursor_row - 1, self.cursor_col);
        let after_anchor = self
            .selection_anchor
            .map(|a| Pos::new(a.row.saturating_sub(1), a.col));
        self.record_edit_with_selection(
            start,
            end,
            &replacement,
            EditKind::Other,
            after_cursor,
            after_anchor,
        );
    }

    /// Swap the current line (or selected line block) down by one line (`Alt+Down`).
    pub fn move_lines_down(&mut self) {
        let (first_row, last_row) = match self.selection_range() {
            Some((start, end)) => (start.row, end.row),
            None => (self.cursor_row, self.cursor_row),
        };
        if last_row + 1 >= self.lines.len() {
            return;
        }
        let next = last_row + 1;
        let mut replacement = String::new();
        replacement.push_str(&self.lines[next]);
        for line in &self.lines[first_row..=last_row] {
            replacement.push('\n');
            replacement.push_str(line);
        }
        let start = Pos::new(first_row, 0);
        let end = Pos::new(next, char_len(&self.lines[next]));
        let after_cursor = Pos::new(self.cursor_row + 1, self.cursor_col);
        let after_anchor = self.selection_anchor.map(|a| Pos::new(a.row + 1, a.col));
        self.record_edit_with_selection(
            start,
            end,
            &replacement,
            EditKind::Other,
            after_cursor,
            after_anchor,
        );
    }

    /// Insert a single typed character with smart auto-closing pairs (`()[]{}"'\``)
    /// and closing-delimiter skip-over.
    pub fn insert_char_smart(&mut self, ch: char) {
        if self.selection_range().is_none() {
            let line = self
                .lines
                .get(self.cursor_row)
                .map(String::as_str)
                .unwrap_or("");
            let next_ch = line.chars().nth(self.cursor_col);
            // Skip over an already-present closing delimiter instead of duplicating it.
            if matches!(ch, ')' | ']' | '}' | '"' | '\'' | '`') && next_ch == Some(ch) {
                self.cursor_col += 1;
                return;
            }
            if let Some(close) = matching_closer(ch) {
                let can_pair = next_ch.is_none_or(|n| {
                    n.is_whitespace() || matches!(n, ')' | ']' | '}' | ',' | ';' | ':')
                });
                let prev_ch = self
                    .cursor_col
                    .checked_sub(1)
                    .and_then(|c| line.chars().nth(c));
                let quote_ok = !matches!(ch, '"' | '\'' | '`')
                    || prev_ch.is_none_or(|p| !p.is_alphanumeric() && p != '_');
                if can_pair && quote_ok {
                    let pair = format!("{ch}{close}");
                    let pos = self.cursor();
                    self.record_edit_with_selection(
                        pos,
                        pos,
                        &pair,
                        EditKind::Other,
                        Pos::new(pos.row, pos.col + 1),
                        None,
                    );
                    return;
                }
            }
        }
        let mut buf = [0u8; 4];
        self.insert_str(ch.encode_utf8(&mut buf));
    }

    /// Backspace that also removes the matching closing delimiter when deleting
    /// an empty pair like `(|)`, `[|]`, `{|}`, `"|"`.
    pub fn backspace_smart(&mut self) {
        if self.selection_range().is_none()
            && self.cursor_col > 0
            && let Some(line) = self.lines.get(self.cursor_row)
        {
            let prev = line.chars().nth(self.cursor_col - 1);
            let next = line.chars().nth(self.cursor_col);
            if let (Some(open), Some(close)) = (prev, next)
                && matching_closer(open) == Some(close)
            {
                let start = Pos::new(self.cursor_row, self.cursor_col - 1);
                let end = Pos::new(self.cursor_row, self.cursor_col + 1);
                self.record_edit_with_selection(start, end, "", EditKind::Other, start, None);
                return;
            }
        }
        self.backspace();
    }

    /// Find the matching bracket position for a bracket under or immediately before
    /// the cursor (bounded ±200 lines so large files stay O(1) per frame).
    pub fn matching_bracket(&self) -> Option<(Pos, Pos)> {
        let line = self.lines.get(self.cursor_row)?;
        let chars: Vec<char> = line.chars().collect();
        let candidates = [
            self.cursor_col.checked_sub(1),
            (self.cursor_col < chars.len()).then_some(self.cursor_col),
        ];
        for col in candidates.into_iter().flatten() {
            let ch = *chars.get(col)?;
            let origin = Pos::new(self.cursor_row, col);
            match ch {
                '(' | '[' | '{' => {
                    let close = matching_closer(ch)?;
                    let max_row = (self.cursor_row + 200).min(self.lines.len().saturating_sub(1));
                    let mut depth = 0usize;
                    for r in self.cursor_row..=max_row {
                        let start_c = if r == self.cursor_row { col } else { 0 };
                        for (c, item) in self.lines[r].chars().enumerate().skip(start_c) {
                            if item == ch {
                                depth += 1;
                            } else if item == close {
                                depth = depth.saturating_sub(1);
                                if depth == 0 {
                                    return Some((origin, Pos::new(r, c)));
                                }
                            }
                        }
                    }
                }
                ')' | ']' | '}' => {
                    let open = matching_opener(ch)?;
                    let min_row = self.cursor_row.saturating_sub(200);
                    let mut depth = 0usize;
                    for r in (min_row..=self.cursor_row).rev() {
                        let row_chars: Vec<char> = self.lines[r].chars().collect();
                        let end_c = if r == self.cursor_row {
                            col
                        } else {
                            row_chars.len().saturating_sub(1)
                        };
                        if row_chars.is_empty() {
                            continue;
                        }
                        for c in (0..=end_c.min(row_chars.len() - 1)).rev() {
                            let item = row_chars[c];
                            if item == ch {
                                depth += 1;
                            } else if item == open {
                                depth = depth.saturating_sub(1);
                                if depth == 0 {
                                    return Some((origin, Pos::new(r, c)));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Push selection highlight, indent guides, matching-bracket highlights, and
    /// subtle active-line quads for the visible editor viewport.
    pub fn push_overlay_quads(
        &self,
        content: Rect,
        row_band: Rect,
        frame: &Frame,
        metrics: CellMetrics,
        theme: &Theme,
        quads: &mut Vec<Quad>,
    ) {
        let visible_rows = frame.rows.len();
        let visible_cols = frame.cols;
        if self.cursor_row >= self.scroll_row && self.cursor_row < self.scroll_row + visible_rows {
            let y = content.y + (self.cursor_row - self.scroll_row) as f32 * metrics.height;
            quads.push(Quad::new(
                row_band.x,
                y,
                row_band.width,
                metrics.height,
                to_linear(theme.sidebar_hover, 0.35),
            ));
        }

        // Subtle 1px indent guides every TAB_WIDTH visual columns of leading whitespace.
        let guide_color = to_linear(theme.border, 0.42);
        for row_index in 0..visible_rows {
            let line_index = self.scroll_row + row_index;
            let Some(line) = self.lines.get(line_index) else {
                break;
            };
            let mut leading = 0usize;
            for b in line.bytes() {
                if b == b' ' {
                    leading += 1;
                } else if b == b'\t' {
                    leading += TAB_WIDTH - (leading % TAB_WIDTH);
                } else {
                    break;
                }
            }
            let mut col = TAB_WIDTH;
            while col < leading {
                if col >= self.scroll_col && col < self.scroll_col + visible_cols {
                    let gx = content.x + (col - self.scroll_col) as f32 * metrics.width;
                    let gy = content.y + row_index as f32 * metrics.height;
                    quads.push(Quad::new(gx, gy, 1.0, metrics.height, guide_color));
                }
                col += TAB_WIDTH;
            }
        }

        // Matching bracket highlight pair.
        if let Some((a, b)) = self.matching_bracket() {
            let bracket_bg = to_linear(theme.accent, 0.24);
            let bracket_bar = to_linear(theme.accent, 0.85);
            for pos in [a, b] {
                let vis_col = self.line_col_to_visual(pos.row, pos.col);
                if pos.row >= self.scroll_row
                    && pos.row < self.scroll_row + visible_rows
                    && vis_col >= self.scroll_col
                    && vis_col < self.scroll_col + visible_cols
                {
                    let bx = content.x + (vis_col - self.scroll_col) as f32 * metrics.width;
                    let by = content.y + (pos.row - self.scroll_row) as f32 * metrics.height;
                    quads.push(Quad::rounded(
                        bx,
                        by,
                        metrics.width,
                        metrics.height,
                        2.0,
                        bracket_bg,
                    ));
                    quads.push(Quad::new(
                        bx,
                        by + metrics.height - 2.0,
                        metrics.width,
                        2.0,
                        bracket_bar,
                    ));
                }
            }
        }

        let Some((start, end)) = self.selection_range() else {
            return;
        };
        let selection_color = to_linear(theme.selection, 1.0);
        for row_index in 0..visible_rows {
            let line_index = self.scroll_row + row_index;
            if line_index < start.row || line_index > end.row {
                continue;
            }
            let line_vis_len = self
                .lines
                .get(line_index)
                .map_or(0, |line| Self::line_visual_len(line));
            let sel_start = if line_index == start.row {
                self.line_col_to_visual(line_index, start.col)
            } else {
                0
            };
            let sel_end = if line_index == end.row {
                self.line_col_to_visual(line_index, end.col)
            } else {
                line_vis_len + 1
            };
            if sel_end <= self.scroll_col {
                continue;
            }
            let vis_start = sel_start.saturating_sub(self.scroll_col);
            let vis_end = sel_end.saturating_sub(self.scroll_col).min(visible_cols);
            if vis_end <= vis_start {
                continue;
            }
            quads.push(Quad::new(
                content.x + vis_start as f32 * metrics.width,
                content.y + row_index as f32 * metrics.height,
                (vis_end - vis_start) as f32 * metrics.width,
                metrics.height,
                selection_color,
            ));
        }
    }

    /// Push highlight quads for in-file search matches visible in the viewport.
    #[allow(clippy::too_many_arguments)]
    pub fn push_search_match_quads(
        &self,
        content: Rect,
        frame: &Frame,
        metrics: CellMetrics,
        theme: &Theme,
        matches: &[crate::ide_search::FileMatch],
        current_index: usize,
        quads: &mut Vec<Quad>,
    ) {
        let visible_rows = frame.rows.len();
        let visible_cols = frame.cols;
        let other_bg = to_linear(theme.ansi[3], 0.24);
        let active_bg = to_linear(theme.ansi[3], 0.52);
        let active_bar = to_linear(theme.accent, 0.95);
        for (idx, m) in matches.iter().enumerate() {
            if m.row < self.scroll_row || m.row >= self.scroll_row + visible_rows {
                continue;
            }
            let start_vcol = self.line_col_to_visual(m.row, m.col_start);
            let end_vcol = self.line_col_to_visual(m.row, m.col_end);
            if end_vcol <= self.scroll_col {
                continue;
            }
            let vis_start = start_vcol.saturating_sub(self.scroll_col);
            let vis_end = end_vcol.saturating_sub(self.scroll_col).min(visible_cols);
            if vis_end <= vis_start {
                continue;
            }
            let mx = content.x + vis_start as f32 * metrics.width;
            let my = content.y + (m.row - self.scroll_row) as f32 * metrics.height;
            let mw = (vis_end - vis_start) as f32 * metrics.width;
            let is_current = idx == current_index;
            quads.push(Quad::rounded(
                mx,
                my,
                mw,
                metrics.height,
                2.0,
                if is_current { active_bg } else { other_bg },
            ));
            if is_current {
                quads.push(Quad::new(
                    mx,
                    my + metrics.height - 2.0,
                    mw,
                    2.0,
                    active_bar,
                ));
            }
        }
    }
}

fn push_editor_char(row: &mut Row, ch: char, color: crate::term::color::Rgb) {
    let start = row.text.len();
    row.text.push(ch);
    let end = row.text.len();
    if let Some(last) = row.runs.last_mut()
        && last.color == color
        && last.range.end == start
    {
        last.range.end = end;
    } else {
        row.runs.push(Run::plain(start..end, color));
    }
}

fn matching_closer(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

fn matching_opener(ch: char) -> Option<char> {
    match ch {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    Word,
    Punct,
}

fn char_class(ch: char) -> CharClass {
    if ch.is_whitespace() {
        CharClass::Whitespace
    } else if ch.is_alphanumeric() || ch == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

fn char_len(line: &str) -> usize {
    line.chars().count()
}

fn byte_index(line: &str, char_index: usize) -> usize {
    line.char_indices()
        .nth(char_index)
        .map(|(byte, _)| byte)
        .unwrap_or(line.len())
}

#[cfg(test)]
#[path = "tests/editor.rs"]
mod tests;
