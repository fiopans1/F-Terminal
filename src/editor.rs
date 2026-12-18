use std::borrow::Cow;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};

use crate::highlight::StyledSpan;
use crate::ide::editorconfig::{self, EditorConfigProps};
use crate::ide_search::CommentStyle;
use crate::layout::Rect;
use crate::render::CellMetrics;
use crate::render::quads::Quad;
use crate::term::color::{Theme, to_linear};
use crate::term::frame::{Cursor, CursorShapeKind, Frame, Row, Run};

pub const MAX_EDITOR_BYTES: usize = 2 * 1024 * 1024;
const MAX_BYTES: usize = MAX_EDITOR_BYTES;
const MAX_UNDO_OPS: usize = 512;
const MAX_UNDO_BYTES: usize = 2 * 1024 * 1024;
const MAX_COALESCE_BYTES: usize = 256;
pub const TAB_WIDTH: usize = 4;

/// Detected text encoding for an open file, preserved across save.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Latin1,
}

impl FileEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Latin1 => "Latin-1",
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<(String, Self)> {
        if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len() >= 2 {
            let units: Vec<u16> = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            let text = String::from_utf16_lossy(&units);
            return Ok((text, Self::Utf16Le));
        }
        if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 2 {
            let units: Vec<u16> = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            let text = String::from_utf16_lossy(&units);
            return Ok((text, Self::Utf16Be));
        }
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            let rest = &bytes[3..];
            if rest.contains(&0) {
                bail!("looks like a binary file");
            }
            if let Ok(text) = std::str::from_utf8(rest) {
                return Ok((text.to_owned(), Self::Utf8Bom));
            }
        }
        if bytes.contains(&0) {
            bail!("looks like a binary file");
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => Ok((text.to_owned(), Self::Utf8)),
            Err(_) => {
                // Decode as ISO-8859-1 / Latin-1 so legacy non-UTF-8 files still open cleanly.
                let text: String = bytes.iter().map(|&b| b as char).collect();
                Ok((text, Self::Latin1))
            }
        }
    }

    pub fn encode(self, text: &str) -> Vec<u8> {
        match self {
            Self::Utf8 => text.as_bytes().to_vec(),
            Self::Utf8Bom => {
                let mut out = Vec::with_capacity(3 + text.len());
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
                out.extend_from_slice(text.as_bytes());
                out
            }
            Self::Utf16Le => {
                let mut out = Vec::with_capacity(2 + text.len() * 2);
                out.extend_from_slice(&[0xFF, 0xFE]);
                for unit in text.encode_utf16() {
                    out.extend_from_slice(&unit.to_le_bytes());
                }
                out
            }
            Self::Utf16Be => {
                let mut out = Vec::with_capacity(2 + text.len() * 2);
                out.extend_from_slice(&[0xFE, 0xFF]);
                for unit in text.encode_utf16() {
                    out.extend_from_slice(&unit.to_be_bytes());
                }
                out
            }
            Self::Latin1 => text
                .chars()
                .map(|ch| {
                    let cp = ch as u32;
                    if cp <= 0xFF { cp as u8 } else { b'?' }
                })
                .collect(),
        }
    }
}

/// Detected line-ending convention preserved when saving.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
}

impl LineEnding {
    pub fn detect(text: &str) -> Self {
        let crlf = text.matches("\r\n").count();
        let lf = text.bytes().filter(|&b| b == b'\n').count();
        if crlf > 0 && crlf * 2 >= lf {
            Self::Crlf
        } else {
            Self::Lf
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Lf => Self::Crlf,
            Self::Crlf => Self::Lf,
        }
    }
}

/// Additional simultaneous cursor/selection for multicursor editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtraCursor {
    pub pos: Pos,
    pub anchor: Option<Pos>,
}

impl ExtraCursor {
    pub fn selection_range(self) -> Option<(Pos, Pos)> {
        let anchor = self.anchor?;
        if anchor == self.pos {
            None
        } else if anchor < self.pos {
            Some((anchor, self.pos))
        } else {
            Some((self.pos, anchor))
        }
    }
}

/// A collapsible code block spanning `start_row..=end_row` (inclusive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FoldRegion {
    pub start_row: usize,
    pub end_row: usize,
}

/// Visual row produced after applying code folding and optional soft word wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualRow {
    pub logical_row: usize,
    pub vcol_start: usize,
    pub vcol_end: usize,
    pub is_continuation: bool,
    pub folded_count: usize,
}

/// Detected indentation convention for an open file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndentStyle {
    Tabs,
    Spaces(usize),
}

impl IndentStyle {
    pub fn detect(path: &Path, lines: &[String]) -> Self {
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && (name.eq_ignore_ascii_case("Makefile")
                || name.eq_ignore_ascii_case("GNUmakefile")
                || name.ends_with(".mk"))
        {
            return Self::Tabs;
        }
        let mut tab_lines = 0usize;
        let mut space_lines = 0usize;
        let mut delta_2 = 0usize;
        let mut delta_4 = 0usize;
        let mut prev_spaces = 0usize;

        for line in lines.iter().take(300) {
            if line.trim().is_empty() {
                continue;
            }
            if line.starts_with('\t') {
                tab_lines += 1;
                prev_spaces = 0;
            } else {
                let spaces = line.bytes().take_while(|&b| b == b' ').count();
                if spaces >= 2 {
                    space_lines += 1;
                    let diff = spaces.abs_diff(prev_spaces);
                    if diff == 2 || (prev_spaces == 0 && spaces == 2) {
                        delta_2 += 1;
                    } else if diff == 4 || (prev_spaces == 0 && spaces == 4) {
                        delta_4 += 1;
                    }
                }
                prev_spaces = spaces;
            }
        }
        if tab_lines > 0 && tab_lines >= space_lines {
            Self::Tabs
        } else if delta_2 > 0 && delta_2 >= delta_4 {
            Self::Spaces(2)
        } else {
            Self::Spaces(TAB_WIDTH)
        }
    }

    pub fn width(self, tab_width: usize) -> usize {
        match self {
            Self::Tabs => tab_width.max(1),
            Self::Spaces(n) => n.clamp(1, 16),
        }
    }

    pub fn label(self, tab_width: usize) -> String {
        match self {
            Self::Tabs => format!("Tabs: {}", tab_width.max(1)),
            Self::Spaces(n) => format!("Spaces: {}", n.clamp(1, 16)),
        }
    }

    fn unit_string(self) -> String {
        match self {
            Self::Tabs => "\t".to_owned(),
            Self::Spaces(n) => " ".repeat(n.clamp(1, 16)),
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
    pub tab_width: usize,
    pub encoding: FileEncoding,
    pub line_ending: LineEnding,
    pub editorconfig: EditorConfigProps,
    pub extra_cursors: Vec<ExtraCursor>,
    pub word_wrap: bool,
    pub folded_regions: Vec<FoldRegion>,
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

        let (text, encoding) = FileEncoding::decode(&bytes)
            .with_context(|| format!("failed to decode {}", path.display()))?;
        let detected_eol = LineEnding::detect(&text);
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }

        let ec = editorconfig::resolve_for(path);
        let indent_style = ec
            .indent_style
            .unwrap_or_else(|| IndentStyle::detect(path, &lines));
        let tab_width = ec
            .tab_width
            .or(ec.indent_size)
            .unwrap_or(match indent_style {
                IndentStyle::Spaces(n) => n,
                IndentStyle::Tabs => TAB_WIDTH,
            })
            .clamp(1, 16);
        let is_empty_file = lines.len() == 1 && lines[0].is_empty();
        let line_ending = if is_empty_file {
            ec.end_of_line.unwrap_or(detected_eol)
        } else {
            detected_eol
        };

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
            tab_width,
            encoding,
            line_ending,
            editorconfig: ec,
            extra_cursors: Vec::new(),
            word_wrap: false,
            folded_regions: Vec::new(),
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            undo_bytes: 0,
            next_op_id: 1,
            saved_state_id: Some(0),
            coalesce_broken: true,
        })
    }

    pub fn save(&mut self) -> Result<()> {
        if self.editorconfig.trim_trailing_whitespace == Some(true) {
            for line in &mut self.lines {
                let trimmed_len = line.trim_end_matches([' ', '\t']).len();
                line.truncate(trimmed_len);
            }
            self.cursor_col = self.cursor_col.min(char_len(&self.lines[self.cursor_row]));
        }
        if self.editorconfig.insert_final_newline == Some(true)
            && self.lines.last().is_some_and(|l| !l.is_empty())
        {
            self.lines.push(String::new());
        }
        let joined = self.lines.join(self.line_ending.as_str());
        let encoded = self.encoding.encode(&joined);
        fs::write(&self.path, encoded)
            .with_context(|| format!("failed to write {}", self.path.display()))?;
        self.saved_state_id = Some(self.current_state_id());
        self.dirty = false;
        self.coalesce_broken = true;
        self.disk_modified = fs::metadata(&self.path)
            .and_then(|meta| meta.modified())
            .ok();
        Ok(())
    }

    /// Toggle LF <-> CRLF line endings for saving and mark buffer dirty.
    pub fn toggle_line_ending(&mut self) {
        self.line_ending = self.line_ending.toggle();
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Replace the entire buffer contents as a single atomic undoable edit
    /// (used by external code formatters), preserving cursor row/col where possible.
    pub fn replace_entire_text(&mut self, new_text: &str) -> bool {
        let normalized = new_text.replace("\r\n", "\n").replace('\r', "\n");
        let current = self.lines.join("\n");
        if current == normalized {
            return false;
        }
        let old_cursor = self.cursor();
        let last_row = self.lines.len().saturating_sub(1);
        let last_col = char_len(&self.lines[last_row]);
        self.extra_cursors.clear();
        self.folded_regions.clear();
        let new_lines_count = normalized.split('\n').count().max(1);
        let target_row = old_cursor.row.min(new_lines_count.saturating_sub(1));
        self.record_edit_with_selection(
            Pos::new(0, 0),
            Pos::new(last_row, last_col),
            &normalized,
            EditKind::Other,
            Pos::new(target_row, old_cursor.col),
            None,
        );
        true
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

    pub fn has_extra_cursors(&self) -> bool {
        !self.extra_cursors.is_empty()
    }

    pub fn clear_extra_cursors(&mut self) {
        self.extra_cursors.clear();
    }

    /// Add or toggle a secondary cursor at `(row, col)` (`Alt+Click`).
    pub fn add_cursor_at(&mut self, row: usize, col: usize) {
        self.coalesce_broken = true;
        let row = row.min(self.lines.len().saturating_sub(1));
        let col = col.min(char_len(&self.lines[row]));
        let pos = Pos::new(row, col);
        if pos == self.cursor() {
            return;
        }
        if let Some(idx) = self.extra_cursors.iter().position(|c| c.pos == pos) {
            self.extra_cursors.remove(idx);
        } else {
            self.extra_cursors.push(ExtraCursor { pos, anchor: None });
        }
    }

    /// Select the word under cursor, or add the next matching occurrence as a
    /// new cursor selection (`Cmd/Ctrl+D`).
    pub fn select_next_occurrence(&mut self) -> bool {
        self.coalesce_broken = true;
        let Some((prim_start, prim_end)) = self.selection_range() else {
            self.select_word_at(self.cursor_row, self.cursor_col);
            return self.has_selection();
        };
        if prim_start.row != prim_end.row {
            return false;
        }
        let needle = self.extract_range(prim_start, prim_end);
        if needle.is_empty() {
            return false;
        }

        let mut existing: Vec<(Pos, Pos)> = vec![(prim_start, prim_end)];
        for ec in &self.extra_cursors {
            if let Some(range) = ec.selection_range() {
                existing.push(range);
            }
        }
        existing.sort();
        let search_after = existing
            .iter()
            .map(|(_, end)| *end)
            .max()
            .unwrap_or(prim_end);

        let total = self.lines.len();
        let needle_chars = needle.chars().count();
        for step in 0..=total {
            let row = (search_after.row + step) % total;
            let line = &self.lines[row];
            let start_char = if step == 0 { search_after.col } else { 0 };
            let start_byte = byte_index(line, start_char);
            let mut offset = start_byte;
            while let Some(rel) = line[offset..].find(&needle) {
                let abs_byte = offset + rel;
                let col_start = line[..abs_byte].chars().count();
                let col_end = col_start + needle_chars;
                let candidate = (Pos::new(row, col_start), Pos::new(row, col_end));
                if !existing.contains(&candidate) {
                    self.unfold_containing(row);
                    self.extra_cursors.push(ExtraCursor {
                        pos: candidate.1,
                        anchor: Some(candidate.0),
                    });
                    return true;
                }
                offset = abs_byte + needle.len().max(1);
            }
        }
        false
    }

    fn all_cursors_sorted(&self) -> Vec<(bool, Pos, Option<Pos>)> {
        let mut all = Vec::with_capacity(1 + self.extra_cursors.len());
        all.push((true, self.cursor(), self.selection_anchor));
        for ec in &self.extra_cursors {
            all.push((false, ec.pos, ec.anchor));
        }
        all.sort_by_key(|(_, pos, anchor)| {
            let start = anchor.map_or(*pos, |a| a.min(*pos));
            (start, *pos)
        });
        all
    }

    /// Apply a simultaneous replacement at every cursor/selection as a single
    /// atomic undo step. `build_replacement` receives `(cursor_index, total_cursors, selected_or_empty)`.
    fn apply_multicursor_edit<F>(&mut self, mut build_replacement: F)
    where
        F: FnMut(usize, usize, Pos, Option<(Pos, Pos)>) -> (Pos, Pos, String),
    {
        let cursors = self.all_cursors_sorted();
        let total = cursors.len();
        if total <= 1 {
            return;
        }
        let mut ops: Vec<(bool, Pos, Pos, String)> = Vec::with_capacity(total);
        for (idx, (is_primary, pos, anchor)) in cursors.into_iter().enumerate() {
            let sel = anchor.and_then(|a| {
                if a == pos {
                    None
                } else if a < pos {
                    Some((a, pos))
                } else {
                    Some((pos, a))
                }
            });
            let (s, e, repl) = build_replacement(idx, total, pos, sel);
            ops.push((is_primary, s, e, repl));
        }
        let min_row = ops.iter().map(|(_, s, _, _)| s.row).min().unwrap_or(0);
        let max_row = ops
            .iter()
            .map(|(_, _, e, _)| e.row)
            .max()
            .unwrap_or(min_row);

        let mut scratch: Vec<String> = self.lines[min_row..=max_row].to_vec();
        // Apply from bottom-right to top-left so earlier coordinates stay valid.
        for (_, s, e, repl) in ops.iter().rev() {
            let ls = Pos::new(s.row - min_row, s.col);
            let le = Pos::new(e.row - min_row, e.col);
            if ls < le {
                if ls.row == le.row {
                    let b0 = byte_index(&scratch[ls.row], ls.col);
                    let b1 = byte_index(&scratch[ls.row], le.col);
                    scratch[ls.row].replace_range(b0..b1, "");
                } else {
                    let b0 = byte_index(&scratch[ls.row], ls.col);
                    let b1 = byte_index(&scratch[le.row], le.col);
                    let tail = scratch[le.row][b1..].to_owned();
                    scratch[ls.row].truncate(b0);
                    scratch[ls.row].push_str(&tail);
                    scratch.drain((ls.row + 1)..=le.row);
                }
            }
            if !repl.is_empty() {
                let b = byte_index(&scratch[ls.row], ls.col);
                if let Some((first, rest)) = repl.split_once('\n') {
                    let tail = scratch[ls.row].split_off(b);
                    scratch[ls.row].push_str(first);
                    let mut ins: Vec<String> = rest.split('\n').map(str::to_owned).collect();
                    if let Some(last) = ins.last_mut() {
                        last.push_str(&tail);
                    }
                    scratch.splice((ls.row + 1)..(ls.row + 1), ins);
                } else {
                    scratch[ls.row].insert_str(b, repl);
                }
            }
        }

        // Compute final cursor positions in forward document order accounting for
        // cumulative row and same-row column shifts caused by earlier edits.
        let mut final_positions: Vec<(bool, Pos)> = Vec::with_capacity(ops.len());
        let mut cum_row_shift: isize = 0;
        let mut same_row_ref: Option<(usize, isize)> = None;
        for (is_primary, s, e, repl) in &ops {
            let new_lines = repl.matches('\n').count();
            let old_lines = e.row - s.row;
            let base_row = (s.row as isize + cum_row_shift).max(0) as usize;
            let col_shift = match same_row_ref {
                Some((r, dc)) if r == s.row => dc,
                _ => 0,
            };
            let start_col = (s.col as isize + col_shift).max(0) as usize;
            let end_pos = if new_lines == 0 {
                Pos::new(base_row, start_col + char_len(repl))
            } else {
                let last_len = repl.rsplit('\n').next().map_or(0, char_len);
                Pos::new(base_row + new_lines, last_len)
            };
            final_positions.push((*is_primary, end_pos));

            if new_lines == 0 && old_lines == 0 {
                let dc = char_len(repl) as isize - (e.col as isize - s.col as isize);
                same_row_ref = Some((s.row, col_shift + dc));
            } else {
                same_row_ref = None;
            }
            cum_row_shift += new_lines as isize - old_lines as isize;
        }

        let range_start = Pos::new(min_row, 0);
        let range_end = Pos::new(max_row, char_len(&self.lines[max_row]));
        let replacement = scratch.join("\n");
        let primary_pos = final_positions
            .iter()
            .find(|(p, _)| *p)
            .map(|(_, pos)| *pos)
            .unwrap_or(range_start);
        let new_extras: Vec<ExtraCursor> = final_positions
            .into_iter()
            .filter(|(p, _)| !*p)
            .map(|(_, pos)| ExtraCursor { pos, anchor: None })
            .collect();

        self.record_edit_with_selection(
            range_start,
            range_end,
            &replacement,
            EditKind::Other,
            primary_pos,
            None,
        );
        self.extra_cursors = new_extras
            .into_iter()
            .map(|mut ec| {
                ec.pos.row = ec.pos.row.min(self.lines.len().saturating_sub(1));
                ec.pos.col = ec.pos.col.min(char_len(&self.lines[ec.pos.row]));
                ec
            })
            .collect();
    }

    pub fn selected_text(&self) -> Option<String> {
        if self.has_extra_cursors() {
            let mut parts = Vec::new();
            for (_, pos, anchor) in self.all_cursors_sorted() {
                if let Some(a) = anchor
                    && a != pos
                {
                    let (s, e) = if a < pos { (a, pos) } else { (pos, a) };
                    parts.push(self.extract_range(s, e));
                }
            }
            if !parts.is_empty() {
                return Some(parts.join("\n"));
            }
        }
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
        if self.has_extra_cursors() {
            let s = text.to_owned();
            self.apply_multicursor_edit(|_, _, pos, sel| {
                let (start, end) = sel.unwrap_or((pos, pos));
                (start, end, s.clone())
            });
            return;
        }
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

        if self.has_extra_cursors() {
            let per_line: Vec<&str> = text.split('\n').collect();
            let total_cursors = 1 + self.extra_cursors.len();
            let distribute = per_line.len() == total_cursors;
            let full = text.as_ref();
            self.apply_multicursor_edit(|idx, _, pos, sel| {
                let (start, end) = sel.unwrap_or((pos, pos));
                let piece = if distribute { per_line[idx] } else { full };
                (start, end, piece.to_owned())
            });
            return;
        }

        let kind = if !self.has_selection() && !text.contains('\n') && text.chars().count() == 1 {
            EditKind::Insert
        } else {
            EditKind::Other
        };
        self.replace_selection_with(&text, kind);
    }

    pub fn insert_newline(&mut self) {
        if self.has_extra_cursors() {
            self.apply_multicursor_edit(|_, _, pos, sel| {
                let (start, end) = sel.unwrap_or((pos, pos));
                (start, end, "\n".to_owned())
            });
            return;
        }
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
        let opts = crate::ide_search::SearchOptions {
            case_sensitive,
            ..Default::default()
        };
        self.replace_all_with_options(query, replacement, &opts)
            .unwrap_or(0)
    }

    /// Replace every non-overlapping match of `(query, opts)` (supporting regex
    /// and whole-word matching) as a single atomic undo step.
    pub fn replace_all_with_options(
        &mut self,
        query: &str,
        replacement: &str,
        opts: &crate::ide_search::SearchOptions,
    ) -> std::result::Result<usize, String> {
        if query.is_empty() {
            return Ok(0);
        }
        let normalized_repl = if replacement.contains('\r') {
            Cow::Owned(replacement.replace("\r\n", "\n").replace('\r', "\n"))
        } else {
            Cow::Borrowed(replacement)
        };
        let compiled_re = if opts.regex || opts.whole_word {
            Some(crate::ide_search::build_search_regex(query, opts)?)
        } else {
            None
        };

        let mut total_replaced = 0usize;
        let mut first_row: Option<usize> = None;
        let mut last_row: usize = 0;
        let mut updated_rows: Vec<(usize, String)> = Vec::new();

        for (row, line) in self.lines.iter().enumerate() {
            let rebuilt = if let Some(ref re) = compiled_re {
                let count = re.find_iter(line).count();
                if count == 0 {
                    continue;
                }
                total_replaced += count;
                if opts.regex {
                    re.replace_all(line, normalized_repl.as_ref()).into_owned()
                } else {
                    re.replace_all(line, regex::NoExpand(normalized_repl.as_ref()))
                        .into_owned()
                }
            } else {
                let hits = crate::ide_search::find_in_line(line, query, opts.case_sensitive);
                if hits.is_empty() {
                    continue;
                }
                let mut out = String::with_capacity(line.len());
                let mut prev_col = 0usize;
                for (col_start, col_end) in &hits {
                    let b0 = Self::char_to_byte(line, prev_col);
                    let b1 = Self::char_to_byte(line, *col_start);
                    out.push_str(&line[b0..b1]);
                    out.push_str(&normalized_repl);
                    prev_col = *col_end;
                    total_replaced += 1;
                }
                let tail_byte = Self::char_to_byte(line, prev_col);
                out.push_str(&line[tail_byte..]);
                out
            };

            if first_row.is_none() {
                first_row = Some(row);
            }
            last_row = row;
            updated_rows.push((row, rebuilt));
        }

        let Some(first_row) = first_row else {
            return Ok(0);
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
        Ok(total_replaced)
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
        if self.has_extra_cursors() {
            self.apply_multicursor_edit(|_, _, pos, sel| {
                let (start, end) = sel.unwrap_or((pos, pos));
                (start, end, String::new())
            });
            return Some(text);
        }
        self.delete_selection();
        Some(text)
    }

    pub fn backspace(&mut self) {
        if self.has_extra_cursors() {
            let lines_snapshot: Vec<usize> = self.lines.iter().map(|l| char_len(l)).collect();
            self.apply_multicursor_edit(|_, _, pos, sel| {
                if let Some((s, e)) = sel {
                    return (s, e, String::new());
                }
                if pos.col > 0 {
                    (Pos::new(pos.row, pos.col - 1), pos, String::new())
                } else if pos.row > 0 {
                    (
                        Pos::new(pos.row - 1, lines_snapshot[pos.row - 1]),
                        pos,
                        String::new(),
                    )
                } else {
                    (pos, pos, String::new())
                }
            });
            return;
        }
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
        if self.has_extra_cursors() {
            let lines_snapshot: Vec<usize> = self.lines.iter().map(|l| char_len(l)).collect();
            let line_count = lines_snapshot.len();
            self.apply_multicursor_edit(|_, _, pos, sel| {
                if let Some((s, e)) = sel {
                    return (s, e, String::new());
                }
                let line_len = lines_snapshot[pos.row];
                if pos.col < line_len {
                    (pos, Pos::new(pos.row, pos.col + 1), String::new())
                } else if pos.row + 1 < line_count {
                    (pos, Pos::new(pos.row + 1, 0), String::new())
                } else {
                    (pos, pos, String::new())
                }
            });
            return;
        }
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
        let unit = self.indent_style.unit_string();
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
                replacement.push_str(&unit);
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
        self.replace_selection_with(&unit, EditKind::Other);
    }

    /// Unindent the current line or all selected lines by one leading `\t` or
    /// up to one indent unit of leading spaces.
    pub fn unindent(&mut self) {
        let step_width = self.indent_style.width(self.tab_width);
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
                    .take(step_width)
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
        self.extra_cursors.clear();
        self.cursor_row = row.min(self.lines.len().saturating_sub(1));
        self.unfold_containing(self.cursor_row);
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
        self.unfold_containing(target_row);
        let max_scroll = self.lines.len().saturating_sub(visible_rows);
        self.scroll_row = target_row.saturating_sub(visible_rows / 3).min(max_scroll);
    }

    // ------------------------------------------------------------------
    // Code folding & soft word wrap
    // ------------------------------------------------------------------

    /// Compute collapsible code regions (brace/bracket blocks and indented blocks).
    pub fn compute_fold_regions(&self) -> Vec<FoldRegion> {
        let mut regions = Vec::new();
        let total = self.lines.len();
        if total < 2 {
            return regions;
        }
        let max_scan = total.min(20_000);
        // 1. Brace / bracket matching blocks `{ ... }` and `[ ... ]`.
        let mut stack: Vec<(char, usize)> = Vec::new();
        for (row, line) in self.lines.iter().take(max_scan).enumerate() {
            let mut in_single = false;
            let mut in_double = false;
            let mut prev_bs = false;
            for ch in line.chars() {
                if in_double {
                    if ch == '"' && !prev_bs {
                        in_double = false;
                    }
                    prev_bs = ch == '\\' && !prev_bs;
                    continue;
                }
                if in_single {
                    if ch == '\'' && !prev_bs {
                        in_single = false;
                    }
                    prev_bs = ch == '\\' && !prev_bs;
                    continue;
                }
                match ch {
                    '"' => in_double = true,
                    '\'' => in_single = true,
                    '{' | '[' => stack.push((ch, row)),
                    '}' | ']' => {
                        let opener = if ch == '}' { '{' } else { '[' };
                        if let Some(pos) = stack.iter().rposition(|(c, _)| *c == opener) {
                            let (_, start_row) = stack.remove(pos);
                            if row > start_row {
                                regions.push(FoldRegion {
                                    start_row,
                                    end_row: row,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // 2. Indentation-based blocks (Python, YAML, TOML, etc.) for rows not
        //    already starting a brace block.
        let mut has_start = vec![false; max_scan];
        for r in &regions {
            has_start[r.start_row] = true;
        }
        for row in 0..max_scan.saturating_sub(1) {
            if has_start[row] {
                continue;
            }
            let line = &self.lines[row];
            let trimmed = line.trim();
            if trimmed.is_empty()
                || trimmed.starts_with("//")
                || trimmed.starts_with('#')
                || trimmed.starts_with("/*")
            {
                continue;
            }
            let base_indent = leading_visual_indent(line, self.tab_width);
            let mut end_row = row;
            for next in (row + 1)..max_scan {
                let nline = &self.lines[next];
                if nline.trim().is_empty() {
                    continue;
                }
                let next_indent = leading_visual_indent(nline, self.tab_width);
                if next_indent > base_indent {
                    end_row = next;
                } else {
                    break;
                }
            }
            if end_row > row {
                regions.push(FoldRegion {
                    start_row: row,
                    end_row,
                });
            }
        }

        regions.sort_by_key(|r| (r.start_row, std::cmp::Reverse(r.end_row)));
        regions.dedup_by_key(|r| r.start_row);
        regions
    }

    pub fn is_row_hidden(&self, row: usize) -> bool {
        self.folded_regions
            .iter()
            .any(|r| row > r.start_row && row <= r.end_row)
    }

    pub fn fold_end_for_start(&self, row: usize) -> Option<usize> {
        self.folded_regions
            .iter()
            .find(|r| r.start_row == row)
            .map(|r| r.end_row)
    }

    pub fn unfold_containing(&mut self, row: usize) {
        self.folded_regions
            .retain(|r| !(row > r.start_row && row <= r.end_row));
    }

    pub fn toggle_fold_at(&mut self, row: usize) -> bool {
        if let Some(pos) = self.folded_regions.iter().position(|r| r.start_row == row) {
            self.folded_regions.remove(pos);
            return true;
        }
        let candidates = self.compute_fold_regions();
        if let Some(region) = candidates.into_iter().find(|r| r.start_row == row) {
            self.insert_fold(region);
            return true;
        }
        false
    }

    pub fn fold_at_cursor(&mut self) -> bool {
        let row = self.cursor_row;
        let candidates = self.compute_fold_regions();
        // Pick the innermost foldable block containing `row`.
        let best = candidates
            .into_iter()
            .filter(|r| row >= r.start_row && row <= r.end_row)
            .filter(|r| {
                !self
                    .folded_regions
                    .iter()
                    .any(|f| f.start_row == r.start_row)
            })
            .min_by_key(|r| r.end_row - r.start_row);
        if let Some(region) = best {
            self.insert_fold(region);
            return true;
        }
        false
    }

    pub fn unfold_at_cursor(&mut self) -> bool {
        let row = self.cursor_row;
        let before = self.folded_regions.len();
        self.folded_regions
            .retain(|r| !(row >= r.start_row && row <= r.end_row));
        self.folded_regions.len() != before
    }

    pub fn fold_all(&mut self) {
        let candidates = self.compute_fold_regions();
        self.folded_regions.clear();
        for region in candidates {
            if !self.folded_regions.iter().any(|existing| {
                region.start_row >= existing.start_row && region.start_row <= existing.end_row
            }) {
                self.folded_regions.push(region);
            }
        }
        if self.is_row_hidden(self.cursor_row)
            && let Some(enclosing) = self
                .folded_regions
                .iter()
                .find(|r| self.cursor_row > r.start_row && self.cursor_row <= r.end_row)
        {
            self.cursor_row = enclosing.start_row;
            self.cursor_col = self.cursor_col.min(char_len(&self.lines[self.cursor_row]));
        }
    }

    pub fn unfold_all(&mut self) {
        self.folded_regions.clear();
    }

    fn insert_fold(&mut self, region: FoldRegion) {
        self.folded_regions
            .retain(|r| !(r.start_row >= region.start_row && r.end_row <= region.end_row));
        self.folded_regions.push(region);
        self.folded_regions.sort_by_key(|r| r.start_row);
        if self.cursor_row > region.start_row && self.cursor_row <= region.end_row {
            self.cursor_row = region.start_row;
            self.cursor_col = self.cursor_col.min(char_len(&self.lines[self.cursor_row]));
            self.selection_anchor = None;
        }
    }

    /// Build the visible visual rows starting from `self.scroll_row`, honoring
    /// both collapsed code folds and optional soft word wrapping at `cols`.
    pub fn visible_visual_rows(&self, max_rows: usize, cols: usize) -> Vec<VisualRow> {
        let mut out = Vec::with_capacity(max_rows);
        let wrap_cols = cols.max(1);
        let mut logical = self.scroll_row;
        while logical < self.lines.len() && out.len() < max_rows {
            if self.is_row_hidden(logical) {
                logical += 1;
                continue;
            }
            let folded_count = self
                .fold_end_for_start(logical)
                .map(|end| end.saturating_sub(logical))
                .unwrap_or(0);
            if !self.word_wrap || folded_count > 0 {
                let vlen =
                    Self::col_to_visual_with_tab(&self.lines[logical], usize::MAX, self.tab_width);
                out.push(VisualRow {
                    logical_row: logical,
                    vcol_start: 0,
                    vcol_end: vlen,
                    is_continuation: false,
                    folded_count,
                });
            } else {
                let vlen =
                    Self::col_to_visual_with_tab(&self.lines[logical], usize::MAX, self.tab_width);
                if vlen == 0 {
                    out.push(VisualRow {
                        logical_row: logical,
                        vcol_start: 0,
                        vcol_end: 0,
                        is_continuation: false,
                        folded_count: 0,
                    });
                } else {
                    let mut start = 0usize;
                    let mut cont = false;
                    while start < vlen && out.len() < max_rows {
                        let end = (start + wrap_cols).min(vlen);
                        out.push(VisualRow {
                            logical_row: logical,
                            vcol_start: start,
                            vcol_end: end,
                            is_continuation: cont,
                            folded_count: 0,
                        });
                        start = end;
                        cont = true;
                    }
                }
            }
            logical = if folded_count > 0 {
                logical + folded_count + 1
            } else {
                logical + 1
            };
        }
        out
    }

    /// Map a viewport cell `(vis_row, vis_col)` to a logical buffer `(row, col)`,
    /// honoring both code folding and soft word wrap.
    pub fn viewport_cell_to_pos(
        &self,
        vis_row: usize,
        vis_col: usize,
        text_cols: usize,
    ) -> (usize, usize) {
        let rows = self.visible_visual_rows(vis_row + 1, text_cols);
        let Some(vr) = rows.get(vis_row) else {
            let last = self.lines.len().saturating_sub(1);
            return (last, char_len(&self.lines[last]));
        };
        let target_vcol = if self.word_wrap {
            vr.vcol_start + vis_col
        } else {
            self.scroll_col + vis_col
        };
        (
            vr.logical_row,
            self.visual_to_col(vr.logical_row, target_vcol),
        )
    }

    /// Map a viewport cell `(vis_row, vis_col)` to an exact character position
    /// (for hover/Cmd+Click symbols), honoring folding and word wrap.
    pub fn viewport_cell_to_exact_pos(
        &self,
        vis_row: usize,
        vis_col: usize,
        text_cols: usize,
    ) -> Option<(usize, usize)> {
        let rows = self.visible_visual_rows(vis_row + 1, text_cols);
        let vr = rows.get(vis_row)?;
        let target_vcol = if self.word_wrap {
            vr.vcol_start + vis_col
        } else {
            self.scroll_col + vis_col
        };
        let col = self.visual_to_exact_col(vr.logical_row, target_vcol)?;
        Some((vr.logical_row, col))
    }

    /// Visual column width of a line with `\t` expanded to `TAB_WIDTH` stops.
    pub fn line_visual_len(line: &str) -> usize {
        Self::col_to_visual(line, usize::MAX)
    }

    /// Convert a 0-based character column in `line` to a 0-based visual column.
    pub fn col_to_visual(line: &str, char_col: usize) -> usize {
        Self::col_to_visual_with_tab(line, char_col, TAB_WIDTH)
    }

    pub fn col_to_visual_with_tab(line: &str, char_col: usize, tab_width: usize) -> usize {
        let tw = tab_width.max(1);
        let mut vcol = 0usize;
        for (idx, ch) in line.chars().enumerate() {
            if idx >= char_col {
                break;
            }
            if ch == '\t' {
                vcol += tw - (vcol % tw);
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
        let tw = self.tab_width.max(1);
        let mut vcol = 0usize;
        for (idx, ch) in line.chars().enumerate() {
            let width = if ch == '\t' { tw - (vcol % tw) } else { 1 };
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
        let tw = self.tab_width.max(1);
        let mut vcol = 0usize;
        for (idx, ch) in line.chars().enumerate() {
            let width = if ch == '\t' { tw - (vcol % tw) } else { 1 };
            if target_vcol < vcol + width {
                return (ch != '\t').then_some(idx);
            }
            vcol += width;
        }
        None
    }

    /// Visual column of `(row, char_col)`.
    pub fn line_col_to_visual(&self, row: usize, char_col: usize) -> usize {
        self.lines.get(row).map_or(0, |line| {
            Self::col_to_visual_with_tab(line, char_col, self.tab_width)
        })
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
        } else if !self.word_wrap && self.folded_regions.is_empty() {
            if self.cursor_row >= self.scroll_row + rows {
                self.scroll_row = self.cursor_row + 1 - rows;
            }
        } else {
            let vis = self.visible_visual_rows(rows, cols);
            let cursor_in_vis = vis.iter().any(|vr| vr.logical_row == self.cursor_row);
            if !cursor_in_vis {
                self.scroll_row = self.cursor_row.saturating_sub(rows / 2);
            }
        }

        if self.word_wrap {
            self.scroll_col = 0;
        } else {
            let vis_col = self.cursor_visual_col();
            if vis_col < self.scroll_col {
                self.scroll_col = vis_col;
            } else if vis_col >= self.scroll_col + cols {
                self.scroll_col = vis_col + 1 - cols;
            }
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

        // Keep folded regions aligned when lines are inserted or removed.
        if !self.folded_regions.is_empty() {
            let new_added_lines = new_end.row - start.row;
            let delta = new_added_lines as isize - old_removed_lines as isize;
            let edit_end = end.row;
            self.folded_regions.retain_mut(|region| {
                // Drop folds directly intersected by the edit.
                if start.row <= region.end_row && edit_end >= region.start_row {
                    return false;
                }
                if region.start_row > edit_end {
                    region.start_row = (region.start_row as isize + delta).max(0) as usize;
                    region.end_row = (region.end_row as isize + delta).max(0) as usize;
                }
                region.end_row > region.start_row
            });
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

    /// Build the line-number gutter frame for this editor (unwrapped fallback).
    pub fn build_gutter_frame(
        &self,
        gutter: Rect,
        digits: usize,
        metrics: CellMetrics,
        theme: &Theme,
    ) -> Frame {
        self.build_gutter_frame_for_cols(gutter, digits, usize::MAX / 2, metrics, theme)
    }

    /// Build the line-number gutter frame honoring both code folding and soft
    /// word wrap at `text_cols`, showing fold markers on collapsed header rows.
    pub fn build_gutter_frame_for_cols(
        &self,
        gutter: Rect,
        digits: usize,
        text_cols: usize,
        metrics: CellMetrics,
        theme: &Theme,
    ) -> Frame {
        let rows = (gutter.height / metrics.height).floor().max(1.0) as usize;
        let vis_rows = self.visible_visual_rows(rows, text_cols);
        let mut frame_rows = Vec::with_capacity(rows);

        for index in 0..rows {
            let mut row = Row::default();
            if let Some(vr) = vis_rows.get(index)
                && !vr.is_continuation
            {
                let text = if vr.folded_count > 0 {
                    format!(
                        "{:>width$}▸",
                        vr.logical_row + 1,
                        width = digits.saturating_sub(1)
                    )
                } else {
                    format!("{:>width$}", vr.logical_row + 1, width = digits)
                };
                let color = if vr.folded_count > 0 {
                    theme.accent
                } else if vr.logical_row == self.cursor_row {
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
        if !self.word_wrap && self.folded_regions.is_empty() {
            if self.cursor_row >= self.scroll_row
                && self.cursor_row < self.scroll_row + rows
                && vis_col >= self.scroll_col
                && vis_col < self.scroll_col + cols
            {
                return Some(Cursor {
                    row: self.cursor_row - self.scroll_row,
                    col: vis_col - self.scroll_col,
                    shape: CursorShapeKind::Beam,
                });
            }
            return None;
        }
        let vis_rows = self.visible_visual_rows(rows, cols);
        for (row_idx, vr) in vis_rows.iter().enumerate() {
            if vr.logical_row != self.cursor_row {
                continue;
            }
            if self.word_wrap {
                let is_last_seg = vis_rows
                    .get(row_idx + 1)
                    .is_none_or(|next| next.logical_row != vr.logical_row);
                if vis_col >= vr.vcol_start
                    && (vis_col < vr.vcol_end || (is_last_seg && vis_col <= vr.vcol_start + cols))
                {
                    let c = (vis_col - vr.vcol_start).min(cols.saturating_sub(1));
                    return Some(Cursor {
                        row: row_idx,
                        col: c,
                        shape: CursorShapeKind::Beam,
                    });
                }
            } else if vis_col >= self.scroll_col && vis_col < self.scroll_col + cols {
                return Some(Cursor {
                    row: row_idx,
                    col: vis_col - self.scroll_col,
                    shape: CursorShapeKind::Beam,
                });
            }
        }
        None
    }

    /// Build the syntax-highlighted editor text frame for `text` area,
    /// visually expanding real `\t` characters to `self.tab_width` column stops,
    /// honoring collapsed code folds and optional soft word wrap.
    pub fn build_frame(
        &self,
        text_rect: Rect,
        metrics: CellMetrics,
        theme: &Theme,
        show_cursor: bool,
    ) -> Frame {
        let cols = (text_rect.width / metrics.width).floor().max(1.0) as usize;
        let rows = (text_rect.height / metrics.height).floor().max(1.0) as usize;
        let vis_rows = self.visible_visual_rows(rows, cols);
        let tw = self.tab_width.max(1);

        let mut frame_rows = Vec::with_capacity(rows);
        for index in 0..rows {
            let mut row = Row::default();
            if let Some(vr) = vis_rows.get(index)
                && let Some(line) = self.lines.get(vr.logical_row)
            {
                let spans = self
                    .highlight
                    .get(vr.logical_row)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let mut span_idx = 0usize;
                let mut vcol = 0usize;
                let mut emitted_cols = 0usize;
                let start_vcol = if self.word_wrap {
                    vr.vcol_start
                } else {
                    self.scroll_col
                };
                let max_emit = if self.word_wrap {
                    (vr.vcol_end.saturating_sub(vr.vcol_start)).min(cols)
                } else {
                    cols
                };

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
                        let tab_w = tw - (vcol % tw);
                        for _ in 0..tab_w {
                            if vcol >= start_vcol && emitted_cols < max_emit {
                                push_editor_char(&mut row, ' ', color);
                                emitted_cols += 1;
                            }
                            vcol += 1;
                        }
                    } else {
                        if vcol >= start_vcol && emitted_cols < max_emit {
                            push_editor_char(&mut row, ch, color);
                            emitted_cols += 1;
                        }
                        vcol += 1;
                    }
                    if emitted_cols >= max_emit {
                        break;
                    }
                }

                if vr.folded_count > 0 && emitted_cols < cols {
                    let badge = format!(" … {} lines", vr.folded_count);
                    for ch in badge.chars() {
                        if emitted_cols >= cols {
                            break;
                        }
                        push_editor_char(&mut row, ch, theme.accent);
                        emitted_cols += 1;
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
        self.tab_width = fresh.tab_width;
        self.encoding = fresh.encoding;
        self.line_ending = fresh.line_ending;
        self.editorconfig = fresh.editorconfig;
        self.disk_modified = fresh.disk_modified;
        self.dirty = false;
        self.selection_anchor = None;
        self.extra_cursors.clear();
        self.folded_regions.clear();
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

    /// Toggle comments using either line prefixes (`//`, `#`, `--`) or block
    /// wrappers (`<!-- -->`, `/* */`).
    pub fn toggle_comment(&mut self, style: CommentStyle) {
        match style {
            CommentStyle::Line(prefix) => self.toggle_line_comment(prefix),
            CommentStyle::Block(open, close) => self.toggle_block_comment(open, close),
        }
    }

    fn toggle_block_comment(&mut self, open: &str, close: &str) {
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
        let open_sp = format!("{open} ");
        let close_sp = format!(" {close}");
        let all_wrapped = (first_row..=last_row)
            .filter(|&r| !self.lines[r].trim().is_empty())
            .all(|r| {
                let t = self.lines[r].trim();
                t.starts_with(open) && t.ends_with(close) && t.len() >= open.len() + close.len()
            });

        let mut replacement = String::new();
        for (offset, row) in (first_row..=last_row).enumerate() {
            if offset > 0 {
                replacement.push('\n');
            }
            let line = &self.lines[row];
            let indent = line.len() - line.trim_start().len();
            if line.trim().is_empty() {
                replacement.push_str(line);
                continue;
            }
            if all_wrapped {
                let rest = line[indent..].trim_end();
                let inner = rest
                    .strip_prefix(&open_sp)
                    .or_else(|| rest.strip_prefix(open))
                    .unwrap_or(rest);
                let inner = inner
                    .strip_suffix(&close_sp)
                    .or_else(|| inner.strip_suffix(close))
                    .unwrap_or(inner);
                replacement.push_str(&line[..indent]);
                replacement.push_str(inner);
            } else {
                replacement.push_str(&line[..indent]);
                replacement.push_str(&open_sp);
                replacement.push_str(&line[indent..]);
                replacement.push_str(&close_sp);
            }
        }
        let range_start = Pos::new(first_row, 0);
        let range_end = Pos::new(last_row, char_len(&self.lines[last_row]));
        let after_cursor = Pos::new(self.cursor_row, self.cursor_col);
        self.record_edit_with_selection(
            range_start,
            range_end,
            &replacement,
            EditKind::Other,
            after_cursor,
            None,
        );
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
        if self.has_extra_cursors() {
            self.insert_char(ch);
            return;
        }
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
        if self.has_extra_cursors() {
            self.backspace();
            return;
        }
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

    /// Push selection highlight (primary + multicursors), secondary cursor beams,
    /// indent guides, matching-bracket highlights, and active-line quads for the
    /// visible editor viewport (honoring folding and soft word wrap).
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
        let vis_rows = self.visible_visual_rows(visible_rows, visible_cols);
        let tw = self.tab_width.max(1);

        // Active line highlight band (including wrapped continuations).
        for (row_index, vr) in vis_rows.iter().enumerate() {
            if vr.logical_row == self.cursor_row {
                let y = content.y + row_index as f32 * metrics.height;
                quads.push(Quad::new(
                    row_band.x,
                    y,
                    row_band.width,
                    metrics.height,
                    to_linear(theme.sidebar_hover, 0.35),
                ));
            }
        }

        // Subtle 1px indent guides every indent unit of leading whitespace.
        let guide_step = self.indent_style.width(tw);
        let guide_color = to_linear(theme.border, 0.42);
        for (row_index, vr) in vis_rows.iter().enumerate() {
            if vr.is_continuation {
                continue;
            }
            let Some(line) = self.lines.get(vr.logical_row) else {
                continue;
            };
            let leading = leading_visual_indent(line, tw);
            let mut col = guide_step;
            let start_vcol = if self.word_wrap {
                vr.vcol_start
            } else {
                self.scroll_col
            };
            while col < leading {
                if col >= start_vcol && col < start_vcol + visible_cols {
                    let gx = content.x + (col - start_vcol) as f32 * metrics.width;
                    let gy = content.y + row_index as f32 * metrics.height;
                    quads.push(Quad::new(gx, gy, 1.0, metrics.height, guide_color));
                }
                col += guide_step;
            }
        }

        // Matching bracket highlight pair.
        if let Some((a, b)) = self.matching_bracket() {
            let bracket_bg = to_linear(theme.accent, 0.24);
            let bracket_bar = to_linear(theme.accent, 0.85);
            for pos in [a, b] {
                let vis_col = self.line_col_to_visual(pos.row, pos.col);
                for (row_index, vr) in vis_rows.iter().enumerate() {
                    if vr.logical_row != pos.row {
                        continue;
                    }
                    let start_vcol = if self.word_wrap {
                        vr.vcol_start
                    } else {
                        self.scroll_col
                    };
                    let seg_end = if self.word_wrap {
                        vr.vcol_end
                    } else {
                        start_vcol + visible_cols
                    };
                    if vis_col >= start_vcol && vis_col < seg_end.min(start_vcol + visible_cols) {
                        let bx = content.x + (vis_col - start_vcol) as f32 * metrics.width;
                        let by = content.y + row_index as f32 * metrics.height;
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
        }

        // Selection ranges (primary + any multicursor selections).
        let selection_color = to_linear(theme.selection, 1.0);
        let mut selections = Vec::new();
        if let Some(range) = self.selection_range() {
            selections.push(range);
        }
        for ec in &self.extra_cursors {
            if let Some(range) = ec.selection_range() {
                selections.push(range);
            }
        }
        for (start, end) in selections {
            for (row_index, vr) in vis_rows.iter().enumerate() {
                let line_index = vr.logical_row;
                if line_index < start.row || line_index > end.row {
                    continue;
                }
                let line_vis_len = self
                    .lines
                    .get(line_index)
                    .map_or(0, |line| Self::col_to_visual_with_tab(line, usize::MAX, tw));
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
                let start_vcol = if self.word_wrap {
                    vr.vcol_start
                } else {
                    self.scroll_col
                };
                let seg_end_vcol = if self.word_wrap {
                    vr.vcol_end.max(vr.vcol_start + 1)
                } else {
                    start_vcol + visible_cols
                };
                if sel_end <= start_vcol || sel_start >= seg_end_vcol {
                    continue;
                }
                let vis_start = sel_start.saturating_sub(start_vcol);
                let vis_end = sel_end
                    .min(seg_end_vcol)
                    .saturating_sub(start_vcol)
                    .min(visible_cols);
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

        // Secondary multicursor beams.
        if !self.extra_cursors.is_empty() {
            let beam_color = to_linear(theme.cursor, 0.92);
            for ec in &self.extra_cursors {
                let vis_col = self.line_col_to_visual(ec.pos.row, ec.pos.col);
                for (row_index, vr) in vis_rows.iter().enumerate() {
                    if vr.logical_row != ec.pos.row {
                        continue;
                    }
                    let start_vcol = if self.word_wrap {
                        vr.vcol_start
                    } else {
                        self.scroll_col
                    };
                    let seg_end = if self.word_wrap {
                        vr.vcol_end
                    } else {
                        start_vcol + visible_cols
                    };
                    if vis_col >= start_vcol
                        && vis_col <= seg_end
                        && vis_col < start_vcol + visible_cols
                    {
                        let cx = content.x + (vis_col - start_vcol) as f32 * metrics.width;
                        let cy = content.y + row_index as f32 * metrics.height;
                        quads.push(Quad::new(cx, cy, 2.0, metrics.height, beam_color));
                        break;
                    }
                }
            }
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
        let vis_rows = self.visible_visual_rows(visible_rows, visible_cols);
        let other_bg = to_linear(theme.ansi[3], 0.24);
        let active_bg = to_linear(theme.ansi[3], 0.52);
        let active_bar = to_linear(theme.accent, 0.95);
        for (idx, m) in matches.iter().enumerate() {
            let start_vcol_m = self.line_col_to_visual(m.row, m.col_start);
            let end_vcol_m = self.line_col_to_visual(m.row, m.col_end);
            for (row_index, vr) in vis_rows.iter().enumerate() {
                if vr.logical_row != m.row {
                    continue;
                }
                let seg_start = if self.word_wrap {
                    vr.vcol_start
                } else {
                    self.scroll_col
                };
                let seg_end = if self.word_wrap {
                    vr.vcol_end
                } else {
                    seg_start + visible_cols
                };
                if end_vcol_m <= seg_start || start_vcol_m >= seg_end {
                    continue;
                }
                let vis_start = start_vcol_m.saturating_sub(seg_start);
                let vis_end = end_vcol_m
                    .min(seg_end)
                    .saturating_sub(seg_start)
                    .min(visible_cols);
                if vis_end <= vis_start {
                    continue;
                }
                let mx = content.x + vis_start as f32 * metrics.width;
                let my = content.y + row_index as f32 * metrics.height;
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
}

fn leading_visual_indent(line: &str, tab_width: usize) -> usize {
    let tw = tab_width.max(1);
    let mut leading = 0usize;
    for b in line.bytes() {
        if b == b' ' {
            leading += 1;
        } else if b == b'\t' {
            leading += tw - (leading % tw);
        } else {
            break;
        }
    }
    leading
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
