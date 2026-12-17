use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};

use crate::term::color::Theme;

/// A fully resolved view of the visible terminal grid, ready to be rendered.
/// The renderer does not know anything about `alacritty_terminal`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub rows: Vec<Row>,
    pub cols: usize,
    pub cursor: Option<Cursor>,
    /// Effective terminal background, including OSC 11 overrides.
    pub background: Rgb,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// Visible text of the row, with a trailing newline excluded.
    pub text: String,
    /// Foreground and font runs, as byte ranges into `text`.
    pub runs: Vec<Run>,
    /// Background color runs, in columns.
    pub backgrounds: Vec<Background>,
    pub decorations: Vec<Decoration>,
    /// Per-cell column mapping populated when a row has non-ASCII, wide,
    /// spacer, or combining-mark cells. Empty for plain 1-byte-per-column
    /// ASCII rows and editor/diff rows.
    pub cells: Vec<CellSpan>,
}

/// One terminal cell cluster stored inside `Row::text`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellSpan {
    /// Starting terminal grid column of this cell.
    pub col: u16,
    /// Number of terminal columns occupied by this cell (1 or 2).
    pub width: u8,
    /// Start byte offset in `Row::text`.
    pub byte_start: u32,
    /// End byte offset in `Row::text`.
    pub byte_end: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub range: std::ops::Range<usize>,
    pub color: Rgb,
    pub font: Flags,
}

impl Run {
    pub fn plain(range: std::ops::Range<usize>, color: Rgb) -> Self {
        Self {
            range,
            color,
            font: Flags::empty(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecorationKind {
    Underline,
    DoubleUnderline,
    Strike,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decoration {
    pub columns: std::ops::Range<usize>,
    pub color: Rgb,
    pub kind: DecorationKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Background {
    pub start: usize,
    pub end: usize,
    pub color: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub shape: CursorShapeKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShapeKind {
    Block,
    Beam,
    Underline,
}

/// Build a render-ready frame from the terminal state.
pub fn build<T: EventListener>(term: &Term<T>, theme: &Theme) -> Frame {
    let content = term.renderable_content();
    let cols = term.columns();
    let screen_lines = term.screen_lines();
    let colors = content.colors;
    let selection = content.selection;
    let background = theme.resolve(Color::Named(NamedColor::Background), colors);
    let cursor = cursor_for(&content, cols, screen_lines);

    let mut rows: Vec<Row> = Vec::with_capacity(screen_lines);
    let mut row = Row::default();

    for (index, indexed) in content.display_iter.enumerate() {
        if index > 0 && index % cols == 0 {
            rows.push(std::mem::take(&mut row));
        }
        push_cell(
            &mut row,
            indexed.cell,
            indexed.point,
            theme,
            colors,
            selection,
        );
    }

    if rows.len() < screen_lines {
        rows.push(row);
    }
    while rows.len() < screen_lines {
        rows.push(Row::default());
    }

    Frame {
        rows,
        cols,
        cursor,
        background,
    }
}

/// Update only the requested viewport rows from the current grid. The row
/// buffers keep their capacity, so repeated output does not reallocate every
/// line of the screen.
pub fn update_rows<T: EventListener>(
    term: &Term<T>,
    theme: &Theme,
    frame: &mut Frame,
    damaged_rows: &[usize],
) {
    if damaged_rows.is_empty() {
        return;
    }
    let content = term.renderable_content();
    let cols = term.columns();
    let screen_lines = term.screen_lines();
    if frame.cols != cols || frame.rows.len() != screen_lines {
        *frame = build(term, theme);
        return;
    }

    let colors = content.colors;
    let selection = content.selection;
    let cursor = cursor_for(&content, cols, screen_lines);
    for &index in damaged_rows {
        if let Some(row) = frame.rows.get_mut(index) {
            row.text.clear();
            row.runs.clear();
            row.backgrounds.clear();
            row.decorations.clear();
            row.cells.clear();
            let line = Line(index as i32 - content.display_offset as i32);
            let cells = &term.grid()[line];
            for col in 0..cols {
                let column = Column(col);
                push_cell(
                    row,
                    &cells[column],
                    Point::new(line, column),
                    theme,
                    colors,
                    selection,
                );
            }
        }
    }

    frame.background = theme.resolve(Color::Named(NamedColor::Background), colors);
    frame.cursor = cursor;
}

fn push_cell(
    row: &mut Row,
    cell: &alacritty_terminal::term::cell::Cell,
    point: alacritty_terminal::index::Point,
    theme: &Theme,
    colors: &Colors,
    selection: Option<alacritty_terminal::selection::SelectionRange>,
) {
    let selected = selection
        .as_ref()
        .is_some_and(|range| range.contains(point));

    let mut fg = theme.resolve(cell.fg, colors);
    let mut bg = theme.resolve(cell.bg, colors);

    if cell.flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut fg, &mut bg);
    }

    if selected {
        bg = theme.selection;
    }

    // Draw every cell background, including the default one. This lets the
    // pane paint its full area (padding, footer and row-rounding leftovers)
    // with the same color as the TUI, including explicit SGR backgrounds.
    push_background(row, point.column.0, point.column.0 + 1, bg);

    let is_wide_spacer = cell.flags.contains(Flags::WIDE_CHAR_SPACER);
    let is_leading_spacer = cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER);
    let is_wide = cell.flags.contains(Flags::WIDE_CHAR);
    let hidden = cell.flags.contains(Flags::HIDDEN);
    let zerowidth = if hidden || is_leading_spacer {
        None
    } else {
        cell.zerowidth()
    };
    let character = if hidden || is_leading_spacer {
        ' '
    } else {
        cell.c
    };
    let needs_cells = !row.cells.is_empty()
        || is_wide_spacer
        || is_leading_spacer
        || is_wide
        || !character.is_ascii()
        || zerowidth.is_some()
        || point.column.0 != row.text.len();

    if needs_cells && row.cells.is_empty() {
        row.cells.reserve(row.text.len() + 1);
        for column in 0..row.text.len() {
            row.cells.push(CellSpan {
                col: column as u16,
                width: 1,
                byte_start: column as u32,
                byte_end: (column + 1) as u32,
            });
        }
    }

    if !is_wide_spacer {
        let font = cell.flags & (Flags::BOLD | Flags::ITALIC);
        let byte_start = row.text.len();
        push_char(row, character, fg, font);

        if let Some(zerowidth) = zerowidth {
            for character in zerowidth {
                push_char(row, *character, fg, font);
            }
        }
        let byte_end = row.text.len();
        if needs_cells {
            row.cells.push(CellSpan {
                col: point.column.0 as u16,
                width: if is_wide { 2 } else { 1 },
                byte_start: byte_start as u32,
                byte_end: byte_end as u32,
            });
        }
        if !hidden
            && !is_leading_spacer
            && cell
                .flags
                .intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
        {
            let start = point.column.0;
            let end = start + 1 + usize::from(is_wide);
            if cell.flags.intersects(Flags::ALL_UNDERLINES) {
                let kind = if cell.flags.contains(Flags::DOUBLE_UNDERLINE) {
                    DecorationKind::DoubleUnderline
                } else {
                    DecorationKind::Underline
                };
                let color = cell
                    .underline_color()
                    .map_or(fg, |color| theme.resolve(color, colors));
                push_decoration(row, start..end, color, kind);
            }
            if cell.flags.contains(Flags::STRIKEOUT) {
                push_decoration(row, start..end, fg, DecorationKind::Strike);
            }
        }
    }
}

fn cursor_for(
    content: &alacritty_terminal::term::RenderableContent<'_>,
    cols: usize,
    screen_lines: usize,
) -> Option<Cursor> {
    let shape = content.cursor.shape;
    if matches!(shape, CursorShape::Hidden) {
        return None;
    }
    let line = content.cursor.point.line.0 + content.display_offset as i32;
    if line < 0 || line as usize >= screen_lines {
        return None;
    }
    Some(Cursor {
        row: line as usize,
        col: content.cursor.point.column.0.min(cols.saturating_sub(1)),
        shape: match shape {
            CursorShape::Beam => CursorShapeKind::Beam,
            CursorShape::Underline => CursorShapeKind::Underline,
            CursorShape::Block | CursorShape::HollowBlock => CursorShapeKind::Block,
            CursorShape::Hidden => unreachable!(),
        },
    })
}

fn push_char(row: &mut Row, character: char, color: Rgb, font: Flags) {
    let start = row.text.len();
    row.text.push(character);
    let end = row.text.len();

    if let Some(last) = row.runs.last_mut()
        && last.color == color
        && last.font == font
        && last.range.end == start
    {
        last.range.end = end;
        return;
    }

    row.runs.push(Run {
        range: start..end,
        color,
        font,
    });
}

fn push_decoration(
    row: &mut Row,
    columns: std::ops::Range<usize>,
    color: Rgb,
    kind: DecorationKind,
) {
    if let Some(last) = row
        .decorations
        .iter_mut()
        .rev()
        .take(2)
        .find(|last| last.kind == kind)
        && last.color == color
        && last.columns.end == columns.start
    {
        last.columns.end = columns.end;
    } else {
        row.decorations.push(Decoration {
            columns,
            color,
            kind,
        });
    }
}

fn push_background(row: &mut Row, start: usize, end: usize, color: Rgb) {
    if let Some(last) = row.backgrounds.last_mut()
        && last.color == color
        && last.end == start
    {
        last.end = end;
        return;
    }

    row.backgrounds.push(Background { start, end, color });
}

/// Push SGR cell backgrounds, text decorations (underline/strikethrough), and cursor quads.
pub fn push_frame_quads(
    quads: &mut Vec<crate::render::quads::Quad>,
    content: crate::layout::Rect,
    frame: &Frame,
    metrics: crate::render::CellMetrics,
    theme: &Theme,
    scale: f32,
) {
    use crate::render::quads::Quad;
    use crate::term::color::to_linear;

    for (row_index, row) in frame.rows.iter().enumerate() {
        let y = content.y + row_index as f32 * metrics.height;
        for background in &row.backgrounds {
            let x = content.x + background.start as f32 * metrics.width;
            let width = (background.end - background.start) as f32 * metrics.width;
            quads.push(Quad::new(
                x,
                y,
                width,
                metrics.height,
                to_linear(background.color, 1.0),
            ));
        }
        let thickness = scale.max(1.0);
        for decoration in &row.decorations {
            let x = content.x + decoration.columns.start as f32 * metrics.width;
            let width = (decoration.columns.end - decoration.columns.start) as f32 * metrics.width;
            let color = to_linear(decoration.color, 1.0);
            match decoration.kind {
                DecorationKind::Underline | DecorationKind::DoubleUnderline => {
                    quads.push(Quad::new(
                        x,
                        y + metrics.height - thickness,
                        width,
                        thickness,
                        color,
                    ));
                }
                DecorationKind::Strike => {
                    quads.push(Quad::new(
                        x,
                        y + (metrics.height * 0.5).round(),
                        width,
                        thickness,
                        color,
                    ));
                }
            }
        }
    }

    if let Some(cursor) = frame.cursor {
        let x = content.x + cursor.col as f32 * metrics.width;
        let y = content.y + cursor.row as f32 * metrics.height;
        match cursor.shape {
            CursorShapeKind::Block => quads.push(Quad::new(
                x,
                y,
                metrics.width,
                metrics.height,
                to_linear(theme.cursor, 0.5),
            )),
            CursorShapeKind::Beam => quads.push(Quad::new(
                x,
                y,
                2.0,
                metrics.height,
                to_linear(theme.cursor, 0.9),
            )),
            CursorShapeKind::Underline => quads.push(Quad::new(
                x,
                y + metrics.height - 2.0,
                metrics.width,
                2.0,
                to_linear(theme.cursor, 0.9),
            )),
        }
    }
}

#[cfg(test)]
#[path = "../tests/term/frame.rs"]
mod tests;
