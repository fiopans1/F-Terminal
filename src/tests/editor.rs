use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

fn scratch_file(contents: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "f-terminal-editor-{}-{nanos}-{seq}.txt",
        std::process::id()
    ));
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn edits_and_saves_text() {
    let path = scratch_file("hello\nworld\n");
    let mut editor = Editor::open(&path).unwrap();

    editor.insert_str("brave ");
    editor.insert_newline();
    editor.move_down();
    editor.move_end();
    editor.backspace();
    editor.insert_char('!');
    assert!(editor.dirty);

    editor.save().unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert_eq!(saved, "brave \nhello\nworl!\n");

    fs::remove_file(path).unwrap();
}

#[test]
fn backspace_joins_lines() {
    let path = scratch_file("one\ntwo");
    let mut editor = Editor::open(&path).unwrap();
    editor.move_down();
    editor.backspace();
    assert_eq!(editor.lines, vec!["onetwo"]);
    fs::remove_file(path).unwrap();
}

#[test]
fn multiline_paste_preserves_the_suffix_and_unicode_cursor_position() {
    let path = scratch_file("é-tail\nnext");
    let mut editor = Editor::open(&path).unwrap();
    editor.move_right();

    editor.insert_str("😀\t\r\nmid\r終\r\n");

    assert_eq!(editor.lines, ["é😀\t", "mid", "終", "-tail", "next"]);
    assert_eq!((editor.cursor_row, editor.cursor_col), (3, 0));
    assert_eq!(editor.revision, 1);
    assert!(editor.dirty);
    fs::remove_file(path).unwrap();
}

#[test]
fn scrolling_follows_the_cursor() {
    let path = scratch_file("0123456789");
    let mut editor = Editor::open(&path).unwrap();
    editor.move_end();
    editor.ensure_visible(1, 4);
    assert!(editor.scroll_col > 0);
    fs::remove_file(path).unwrap();
}

#[test]
fn detects_external_changes_but_not_its_own_saves() {
    let path = scratch_file("one");
    let mut editor = Editor::open(&path).unwrap();
    assert!(!editor.disk_changed());

    std::thread::sleep(Duration::from_millis(20));
    fs::write(&path, "changed on disk").unwrap();
    assert!(editor.disk_changed());

    editor.insert_char('!');
    editor.save().unwrap();
    assert!(!editor.disk_changed());
    fs::remove_file(path).unwrap();
}

#[test]
fn selection_copy_cut_replace_and_select_all() {
    let path = scratch_file("alpha beta\ngamma delta");
    let mut editor = Editor::open(&path).unwrap();

    editor.select_all();
    assert_eq!(
        editor.selected_text().as_deref(),
        Some("alpha beta\ngamma delta")
    );

    // Typing replaces the active selection in one step.
    editor.insert_str("hello world");
    assert_eq!(editor.lines, ["hello world"]);
    assert!(!editor.has_selection());

    // Shift+Left selects backwards; cut removes and returns it.
    for _ in 0..5 {
        editor.move_left_selecting(true);
    }
    assert_eq!(editor.selected_text().as_deref(), Some("world"));
    assert_eq!(editor.cut_selection().as_deref(), Some("world"));
    assert_eq!(editor.lines, ["hello "]);
    assert!(!editor.has_selection());

    fs::remove_file(path).unwrap();
}

#[test]
fn select_word_and_select_line() {
    let path = scratch_file("fn foo_bar(x: i32) {\n    x + 1\n}");
    let mut editor = Editor::open(&path).unwrap();

    editor.select_word_at(0, 5);
    assert_eq!(editor.selected_text().as_deref(), Some("foo_bar"));

    editor.select_line(0);
    assert_eq!(
        editor.selected_text().as_deref(),
        Some("fn foo_bar(x: i32) {\n")
    );

    editor.select_line(2);
    assert_eq!(editor.selected_text().as_deref(), Some("}"));

    fs::remove_file(path).unwrap();
}

#[test]
fn undo_and_redo_coalesce_typing_and_restore_clean_state() {
    let path = scratch_file("hello");
    let mut editor = Editor::open(&path).unwrap();
    editor.move_end();

    for ch in " world".chars() {
        editor.insert_char(ch);
    }
    assert_eq!(editor.lines, ["hello world"]);
    assert!(editor.dirty);
    assert!(editor.can_undo());

    // First undo reverts the word typed after the space (coalesced).
    assert!(editor.undo());
    assert_eq!(editor.lines, ["hello"]);
    assert!(!editor.dirty);
    assert!(!editor.can_undo());
    assert!(editor.can_redo());

    assert!(editor.redo());
    assert_eq!(editor.lines, ["hello world"]);
    assert!(editor.dirty);

    fs::remove_file(path).unwrap();
}

#[test]
fn undo_and_redo_handle_multiline_selection_replacement() {
    let path = scratch_file("one\ntwo\nthree\nfour");
    let mut editor = Editor::open(&path).unwrap();
    editor.set_cursor(0, 2);
    editor.extend_selection_to(2, 3);
    assert_eq!(editor.selected_text().as_deref(), Some("e\ntwo\nthr"));

    editor.insert_str("X\nY");
    assert_eq!(editor.lines, ["onX", "Yee", "four"]);
    assert!(editor.last_edit_multiline);

    assert!(editor.undo());
    assert_eq!(editor.lines, ["one", "two", "three", "four"]);
    assert_eq!(
        editor.selection_range(),
        Some((Pos::new(0, 2), Pos::new(2, 3)))
    );

    assert!(editor.redo());
    assert_eq!(editor.lines, ["onX", "Yee", "four"]);
    assert!(!editor.has_selection());

    fs::remove_file(path).unwrap();
}

#[test]
fn word_navigation_and_deletion() {
    let path = scratch_file("foo_bar   baz(123)");
    let mut editor = Editor::open(&path).unwrap();

    editor.move_word_right_selecting(false);
    assert_eq!(editor.cursor(), Pos::new(0, 7));
    editor.move_word_right_selecting(false);
    assert_eq!(editor.cursor(), Pos::new(0, 13));
    editor.move_word_left_selecting(true);
    assert_eq!(editor.selected_text().as_deref(), Some("baz"));

    editor.clear_selection();
    editor.move_end();
    editor.delete_word_backward();
    assert_eq!(editor.lines, ["foo_bar   baz(123"]);
    editor.delete_word_backward();
    assert_eq!(editor.lines, ["foo_bar   baz("]);

    editor.undo();
    editor.undo();
    assert_eq!(editor.lines, ["foo_bar   baz(123)"]);

    fs::remove_file(path).unwrap();
}

#[test]
fn indent_unindent_and_auto_indent_on_enter() {
    let path = scratch_file("fn main() {\n    let x = 1;\n    let y = 2;\n}");
    let mut editor = Editor::open(&path).unwrap();

    // Multi-line indent
    editor.set_cursor(1, 0);
    editor.extend_selection_to(2, 10);
    editor.indent();
    assert_eq!(editor.lines[1], "        let x = 1;");
    assert_eq!(editor.lines[2], "        let y = 2;");

    // Multi-line unindent
    editor.unindent();
    assert_eq!(editor.lines[1], "    let x = 1;");
    assert_eq!(editor.lines[2], "    let y = 2;");

    // Auto-indent on Enter
    editor.set_cursor(1, 14);
    editor.insert_newline();
    assert_eq!(editor.lines[2], "    ");
    assert_eq!(editor.cursor(), Pos::new(2, 4));

    // Undo reverts Enter cleanly
    editor.undo();
    assert_eq!(editor.lines.len(), 4);
    assert_eq!(editor.cursor(), Pos::new(1, 14));

    fs::remove_file(path).unwrap();
}

#[test]
fn undo_history_respects_memory_and_count_bounds() {
    let path = scratch_file("");
    let mut editor = Editor::open(&path).unwrap();

    for i in 0..(MAX_UNDO_OPS + 50) {
        editor.insert_str(&format!("line {i}\n"));
    }
    assert!(editor.undo_stack.len() <= MAX_UNDO_OPS);
    assert!(editor.undo_bytes <= MAX_UNDO_BYTES);

    fs::remove_file(path).unwrap();
}

#[test]
fn editing_clears_stale_highlight_on_edited_line_and_shifts_following_lines() {
    use crate::term::color::Rgb;

    let path = scratch_file("first\nsecond\nthird");
    let mut editor = Editor::open(&path).unwrap();
    let color = Rgb {
        r: 100,
        g: 150,
        b: 200,
    };
    editor.highlight = vec![
        vec![StyledSpan { range: 0..5, color }],
        vec![StyledSpan { range: 0..6, color }],
        vec![StyledSpan { range: 0..5, color }],
    ];

    // Typing at the end of line 0 clears its stale spans while keeping lines 1..2 intact.
    editor.move_end();
    editor.insert_str("!!!");
    assert!(editor.highlight[0].is_empty());
    assert_eq!(editor.highlight[1].len(), 1);
    assert_eq!(editor.highlight[2].len(), 1);

    // Inserting a newline shifts lines 1..2 down so their highlight stays aligned.
    editor.insert_newline();
    assert_eq!(editor.highlight.len(), 4);
    assert!(editor.highlight[0].is_empty());
    assert!(editor.highlight[1].is_empty());
    assert_eq!(editor.highlight[2], vec![StyledSpan { range: 0..6, color }]);
    assert_eq!(editor.highlight[3], vec![StyledSpan { range: 0..5, color }]);

    fs::remove_file(path).unwrap();
}

#[test]
fn toggle_comment_duplicate_move_autopair_and_bracket_matching() {
    let path = scratch_file("fn demo() {\n    let x = 1;\n}");
    let mut editor = Editor::open(&path).unwrap();

    // Matching bracket from '{' at end of line 0 to '}' at line 2 col 0.
    editor.set_cursor(0, 10);
    assert_eq!(
        editor.matching_bracket(),
        Some((Pos::new(0, 10), Pos::new(2, 0)))
    );

    // Toggle line comment on line 1 preserves indentation and reverses cleanly.
    editor.set_cursor(1, 4);
    editor.toggle_line_comment("//");
    assert_eq!(editor.lines[1], "    // let x = 1;");
    editor.toggle_line_comment("//");
    assert_eq!(editor.lines[1], "    let x = 1;");

    // Duplicate line and move up/down.
    editor.duplicate_line();
    assert_eq!(editor.lines.len(), 4);
    assert_eq!(editor.lines[2], "    let x = 1;");
    editor.move_lines_up();
    assert_eq!(editor.cursor_row, 1);
    editor.move_lines_down();
    assert_eq!(editor.cursor_row, 2);

    // Smart auto-closing pair, skip-over, and paired backspace.
    editor.set_cursor(1, editor.lines[1].len());
    editor.insert_char_smart('(');
    assert!(editor.lines[1].ends_with("()"));
    editor.backspace_smart();
    assert!(!editor.lines[1].ends_with(')'));

    fs::remove_file(path).unwrap();
}

#[test]
fn preserves_real_tabs_on_open_save_and_detects_indent_style() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-makefile-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let makefile = dir.join("Makefile");
    fs::write(&makefile, "all:\n\techo hi\n").unwrap();

    let mut editor = Editor::open(&makefile).unwrap();
    assert_eq!(editor.indent_style, IndentStyle::Tabs);
    assert_eq!(editor.lines, ["all:", "\techo hi", ""]);

    // Auto-indent on Enter preserves real tab prefix.
    editor.set_cursor(1, 8);
    editor.insert_newline();
    assert_eq!(editor.lines[2], "\t");
    assert_eq!(editor.cursor(), Pos::new(2, 1));

    // Indent / unindent insert and remove literal tabs.
    editor.indent();
    assert_eq!(editor.lines[2], "\t\t");
    editor.unindent();
    assert_eq!(editor.lines[2], "\t");

    editor.save().unwrap();
    let saved = fs::read_to_string(&makefile).unwrap();
    assert_eq!(saved, "all:\n\techo hi\n\t\n");

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn visual_column_mapping_and_build_frame_expand_tabs_across_horizontal_scroll() {
    use crate::term::color::Rgb;

    let path = scratch_file("a\tbc\tZ");
    let mut editor = Editor::open(&path).unwrap();
    let kw_color = Rgb {
        r: 200,
        g: 100,
        b: 50,
    };
    // Highlight "bc" at bytes 2..4.
    editor.highlight = vec![vec![StyledSpan {
        range: 2..4,
        color: kw_color,
    }]];

    // 'a' (vcol 0), '\t' (vcol 1..4, width 3), 'b' (4), 'c' (5), '\t' (6..8, width 2), 'Z' (8)
    assert_eq!(Editor::col_to_visual(&editor.lines[0], 0), 0);
    assert_eq!(Editor::col_to_visual(&editor.lines[0], 1), 1);
    assert_eq!(Editor::col_to_visual(&editor.lines[0], 2), 4);
    assert_eq!(Editor::col_to_visual(&editor.lines[0], 4), 6);
    assert_eq!(Editor::col_to_visual(&editor.lines[0], 5), 8);
    assert_eq!(Editor::line_visual_len(&editor.lines[0]), 9);

    // Clicking inside the tab span snaps to before/after tab; exact lookup returns None on tab.
    assert_eq!(editor.visual_to_col(0, 1), 1);
    assert_eq!(editor.visual_to_col(0, 3), 2);
    assert_eq!(editor.visual_to_exact_col(0, 2), None);
    assert_eq!(editor.visual_to_exact_col(0, 4), Some(2));

    // Scroll horizontally right into the middle of the first tab (vcol 2).
    editor.scroll_col = 2;
    let theme = Theme::foundry();
    let metrics = CellMetrics {
        width: 8.0,
        height: 16.0,
    };
    let rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 56.0, // 7 visible cols
        height: 16.0,
    };
    let frame = editor.build_frame(rect, metrics, &theme, false);
    assert_eq!(frame.rows[0].text, "  bc  Z");
    assert!(!frame.rows[0].text.contains('\t'));
    // "bc" sits at bytes 2..4 in the rendered slice and should carry kw_color.
    assert!(
        frame.rows[0]
            .runs
            .iter()
            .any(|run| run.range == (2..4) && run.color == kw_color)
    );

    fs::remove_file(path).unwrap();
}

#[test]
fn replace_range_and_atomic_replace_all_undo_cleanly() {
    let path = scratch_file("foo bar Foo\nkeep\nFOO_foo");
    let mut editor = Editor::open(&path).unwrap();

    // Single replace_range replacing "foo" with "foobar" (self-containing) returns end after insertion.
    let end = editor.replace_range(Pos::new(0, 0), Pos::new(0, 3), "foobar");
    assert_eq!(end, Pos::new(0, 6));
    assert_eq!(editor.lines[0], "foobar bar Foo");
    assert!(editor.undo());
    assert_eq!(editor.lines[0], "foo bar Foo");

    // Atomic case-insensitive replace_all across multiple lines.
    let count = editor.replace_all("foo", "qux", false);
    assert_eq!(count, 4);
    assert_eq!(editor.lines, ["qux bar qux", "keep", "qux_qux"]);

    // One undo reverts all 4 replacements at once.
    assert!(editor.undo());
    assert_eq!(editor.lines, ["foo bar Foo", "keep", "FOO_foo"]);
    assert!(!editor.dirty);

    // Redo restores all 4 replacements at once.
    assert!(editor.redo());
    assert_eq!(editor.lines, ["qux bar qux", "keep", "qux_qux"]);

    fs::remove_file(path).unwrap();
}

#[test]
fn roundtrips_encodings_and_preserves_or_toggles_crlf() {
    let dir = std::env::temp_dir().join(format!("f-terminal-enc-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);

    // UTF-8 BOM + CRLF
    let bom_path = dir.join("bom.txt");
    let raw_bom = b"\xEF\xBB\xBFalpha\r\nbeta\r\n";
    fs::write(&bom_path, raw_bom).unwrap();
    let mut ed = Editor::open(&bom_path).unwrap();
    assert_eq!(ed.encoding, FileEncoding::Utf8Bom);
    assert_eq!(ed.line_ending, LineEnding::Crlf);
    assert_eq!(ed.lines, ["alpha", "beta", ""]);
    ed.save().unwrap();
    let saved = fs::read(&bom_path).unwrap();
    assert!(saved.starts_with(&[0xEF, 0xBB, 0xBF]));
    assert!(saved.windows(2).any(|w| w == b"\r\n"));

    // Toggle to LF and save
    ed.toggle_line_ending();
    assert_eq!(ed.line_ending, LineEnding::Lf);
    ed.save().unwrap();
    let saved_lf = fs::read(&bom_path).unwrap();
    assert!(!saved_lf.windows(2).any(|w| w == b"\r\n"));

    // UTF-16 LE BOM roundtrip
    let u16_path = dir.join("utf16le.txt");
    let mut u16_bytes = vec![0xFF, 0xFE];
    for unit in "hi\r\ncafé".encode_utf16() {
        u16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(&u16_path, &u16_bytes).unwrap();
    let ed16 = Editor::open(&u16_path).unwrap();
    assert_eq!(ed16.encoding, FileEncoding::Utf16Le);
    assert_eq!(ed16.lines, ["hi", "café"]);

    // Latin-1 fallback
    let latin_path = dir.join("latin1.txt");
    fs::write(&latin_path, b"caf\xE9\n").unwrap();
    let ed_lat = Editor::open(&latin_path).unwrap();
    assert_eq!(ed_lat.encoding, FileEncoding::Latin1);
    assert_eq!(ed_lat.lines, ["café", ""]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn detects_two_space_indent_editorconfig_and_block_comments() {
    let dir = std::env::temp_dir().join(format!("f-terminal-ec-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    fs::write(
        dir.join(".editorconfig"),
        "root = true\n\n[*.html]\nindent_style = space\nindent_size = 2\n",
    )
    .unwrap();
    let html = dir.join("index.html");
    fs::write(&html, "<div>\n  <span>hi</span>\n</div>\n").unwrap();

    let mut ed = Editor::open(&html).unwrap();
    assert_eq!(ed.indent_style, IndentStyle::Spaces(2));
    assert_eq!(ed.tab_width, 2);

    // Block comment toggle (<!-- -->)
    ed.set_cursor(1, 2);
    ed.toggle_comment(crate::ide_search::comment_style(&html));
    assert!(ed.lines[1].contains("<!--") && ed.lines[1].contains("-->"));
    ed.toggle_comment(crate::ide_search::comment_style(&html));
    assert_eq!(ed.lines[1], "  <span>hi</span>");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multicursor_select_next_occurrence_and_atomic_undo() {
    let path = scratch_file("let val = 1;\nlet x = val + val;");
    let mut ed = Editor::open(&path).unwrap();
    ed.set_cursor(0, 4); // on "val"
    assert!(ed.select_next_occurrence()); // selects first "val"
    assert!(ed.select_next_occurrence()); // adds cursor on second "val"
    assert!(ed.select_next_occurrence()); // adds cursor on third "val"
    assert_eq!(ed.extra_cursors.len(), 2);

    ed.insert_str("num");
    assert_eq!(ed.lines, ["let num = 1;", "let x = num + num;"]);

    // One undo reverts all simultaneous multicursor edits
    assert!(ed.undo());
    assert_eq!(ed.lines, ["let val = 1;", "let x = val + val;"]);

    fs::remove_file(path).unwrap();
}

#[test]
fn code_folding_and_word_wrap_visual_rows() {
    let path = scratch_file("fn demo() {\n    let a = 1;\n    let b = 2;\n}\nlet tail = 3;");
    let mut ed = Editor::open(&path).unwrap();
    let regions = ed.compute_fold_regions();
    assert!(!regions.is_empty());
    assert_eq!(regions[0].start_row, 0);
    assert_eq!(regions[0].end_row, 3);

    assert!(ed.toggle_fold_at(0));
    assert!(ed.is_row_hidden(1));
    assert!(ed.is_row_hidden(2));
    assert!(!ed.is_row_hidden(4));

    let vis = ed.visible_visual_rows(10, 40);
    assert_eq!(vis.len(), 2); // line 0 (folded) + line 4
    assert_eq!(vis[0].logical_row, 0);
    assert!(vis[0].folded_count > 0);
    assert_eq!(vis[1].logical_row, 4);

    // Unfold restores all rows; word wrap splits long line across multiple visual rows
    assert!(ed.toggle_fold_at(0));
    assert!(!ed.is_row_hidden(1));
    ed.lines[0] = "abcdefghij1234567890".to_owned();
    ed.word_wrap = true;
    let wrapped = ed.visible_visual_rows(10, 8);
    assert!(wrapped.len() > ed.lines.len());
    assert!(wrapped[1].is_continuation);

    fs::remove_file(path).unwrap();
}
