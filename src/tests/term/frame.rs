use super::*;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::term::Config;

use crate::term::GridSize;

fn frame_for(bytes: &[u8]) -> Frame {
    let size = GridSize { cols: 20, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, bytes);
    build(&term, &Theme::tokyo_night())
}

#[test]
fn plain_text_is_captured() {
    let frame = frame_for(b"hello");

    assert_eq!(frame.rows[0].text.trim_end(), "hello");
    assert_eq!(frame.rows[0].runs.len(), 1);
    assert_eq!(frame.rows[0].runs[0].color, Theme::tokyo_night().foreground);
}

#[test]
fn ansi_colors_are_resolved() {
    let frame = frame_for(b"\x1b[31mred\x1b[0m plain");
    let theme = Theme::tokyo_night();

    assert_eq!(frame.rows[0].text.trim_end(), "red plain");
    assert_eq!(frame.rows[0].runs[0].color, theme.ansi[1]);
    assert_eq!(frame.rows[0].runs[1].color, theme.foreground);
}

#[test]
fn frame_preserves_ansi_font_weights_and_cell_decorations() {
    let frame = frame_for("\x1b[1mA\x1b[0;3mB\x1b[0;4;9m界Z\x1b[0m_".as_bytes());
    let row = &frame.rows[0];
    assert_eq!(row.runs[0].font, Flags::BOLD);
    assert_eq!(row.runs[1].font, Flags::ITALIC);
    assert_eq!(row.runs[2].font, Flags::empty());
    assert_eq!(row.decorations.len(), 2);
    assert_eq!(row.decorations[0].kind, DecorationKind::Underline);
    assert_eq!(row.decorations[1].kind, DecorationKind::Strike);
    assert!(row.decorations.iter().all(|span| span.columns == (2..5)));
}

#[test]
fn backgrounds_are_merged() {
    let frame = frame_for(b"\x1b[44mAB\x1b[0mC");

    let backgrounds = &frame.rows[0].backgrounds;
    assert_eq!(backgrounds.len(), 2);
    assert_eq!(backgrounds[0].start, 0);
    assert_eq!(backgrounds[0].end, 2);
    assert_eq!(backgrounds[0].color, Theme::tokyo_night().ansi[4]);
    assert_eq!(backgrounds[1].start, 2);
    assert_eq!(backgrounds[1].end, 20);
    assert_eq!(backgrounds[1].color, Theme::tokyo_night().background);
}

#[test]
fn cursor_follows_written_text() {
    let frame = frame_for(b"hi");

    let cursor = frame.cursor.expect("cursor should be visible");
    assert_eq!(cursor.row, 0);
    assert_eq!(cursor.col, 2);
}

#[test]
fn partial_row_update_leaves_other_rows_untouched() {
    let size = GridSize { cols: 20, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"hello\nworld");
    let theme = Theme::tokyo_night();
    let mut frame = build(&term, &theme);

    parser.advance(&mut term, b"\rX");
    update_rows(&term, &theme, &mut frame, &[1]);

    assert_eq!(frame.rows[0].text.trim_end(), "hello");
    assert!(frame.rows[1].text.starts_with('X'));
    assert!(frame.rows[1].text.contains("world"));
}

#[test]
fn partial_row_update_matches_a_full_rebuild() {
    let size = GridSize { cols: 20, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"hello\nworld");
    let theme = Theme::tokyo_night();
    let mut frame = build(&term, &theme);
    term.reset_damage();

    parser.advance(&mut term, b"\r\x1b[1;4mX\x1b[0m\n\x1b[3;9mnext");
    let damaged: Vec<usize> = match term.damage() {
        alacritty_terminal::term::TermDamage::Partial(lines) => {
            lines.map(|line| line.line).collect()
        }
        alacritty_terminal::term::TermDamage::Full => (0..size.lines).collect(),
    };
    term.reset_damage();
    update_rows(&term, &theme, &mut frame, &damaged);

    let rebuilt = build(&term, &theme);
    assert_eq!(frame.rows, rebuilt.rows);
    assert_eq!(frame.cursor, rebuilt.cursor);
    assert_eq!(frame.background, rebuilt.background);
}

#[test]
fn plain_ascii_rows_skip_cell_span_allocation() {
    let frame = frame_for(b"plain ascii");
    assert!(frame.rows[0].cells.is_empty());
}

#[test]
fn non_ascii_wide_and_combining_cells_record_exact_columns() {
    let size = GridSize { cols: 20, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, "a\u{f17a} e\u{0301}界Z".as_bytes());
    let frame = build(&term, &Theme::tokyo_night());
    let row = &frame.rows[0];

    let cell_text = |index: usize| {
        let span = row.cells[index];
        &row.text[span.byte_start as usize..span.byte_end as usize]
    };

    assert_eq!(row.cells[0].col, 0);
    assert_eq!(row.cells[0].width, 1);
    assert_eq!(cell_text(0), "a");

    assert_eq!(row.cells[1].col, 1);
    assert_eq!(row.cells[1].width, 1);
    assert_eq!(cell_text(1), "\u{f17a}");

    assert_eq!(row.cells[2].col, 2);
    assert_eq!(cell_text(2), " ");

    assert_eq!(row.cells[3].col, 3);
    assert_eq!(row.cells[3].width, 1);
    assert_eq!(cell_text(3), "e\u{0301}");

    assert_eq!(row.cells[4].col, 4);
    assert_eq!(row.cells[4].width, 2);
    assert_eq!(cell_text(4), "界");

    assert_eq!(row.cells[5].col, 6);
    assert_eq!(row.cells[5].width, 1);
    assert_eq!(cell_text(5), "Z");
    assert_eq!(frame.cursor.unwrap().col, 7);
}

#[test]
fn partial_row_update_clears_cell_spans_when_row_becomes_ascii() {
    let size = GridSize { cols: 10, lines: 2 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, "界ok".as_bytes());
    let theme = Theme::tokyo_night();
    let mut frame = build(&term, &theme);
    assert!(!frame.rows[0].cells.is_empty());

    parser.advance(&mut term, b"\r\x1b[Kplain");
    update_rows(&term, &theme, &mut frame, &[0]);
    assert!(frame.rows[0].cells.is_empty());
    assert_eq!(frame.rows[0].text.trim_end(), "plain");
}
