use super::*;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::index::Line;
use alacritty_terminal::term::Config;

fn line_for(bytes: &[u8]) -> Option<InputLine> {
    let size = GridSize { cols: 40, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, bytes);
    input_line_from(&term, size)
}

#[test]
fn reads_the_cursor_row_and_prompt() {
    let line = line_for(b"user@host:~$ git ch").unwrap();
    assert_eq!(line.row, 0);
    assert_eq!(line.col, 19);
    assert_eq!(&line.text[..19], "user@host:~$ git ch");
    assert_eq!(line.right_limit, 40);
}

#[test]
fn reports_a_right_prompt_limit() {
    let line = line_for(b"user@host:~$ git ch   12:30\x1b[1;20H").unwrap();
    assert_eq!(line.col, 19);
    assert_eq!(line.right_limit, 22);
}

#[test]
fn ignores_alternate_screen() {
    assert!(line_for(b"\x1b[?1049huser@host:~$ git").is_none());
}

#[test]
fn reads_tail_lines_trimmed() {
    let size = GridSize { cols: 40, lines: 6 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"line 1\r\nline 2  \r\nline 3\r\nline 4");
    assert_eq!(
        tail_lines_from(&term, 2),
        vec!["line 3".to_owned(), "line 4".to_owned()]
    );
    assert_eq!(tail_lines_from(&term, 0), Vec::<String>::new());
}

fn search_count(term: &Term<VoidListener>, query: &str) -> usize {
    SearchQuery::new(query).unwrap().matches(term, 2000).len()
}

#[test]
fn search_uses_smart_case() {
    let size = GridSize { cols: 20, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"Hello\r\nhello\r\nHELLO");

    assert_eq!(search_count(&term, "hello"), 3);
    assert_eq!(search_count(&term, "Hello"), 1);
}

#[test]
fn search_treats_the_query_as_a_literal() {
    assert_eq!(regex_literal("a.b[c]"), r"a\.b\[c\]");
    assert_eq!(search_pattern("a.b"), r"(?i)(?:a\.b)");
}

#[test]
fn compiled_search_can_be_reused_after_more_output() {
    let size = GridSize { cols: 20, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    let mut query = SearchQuery::new("prompt").unwrap();

    parser.advance(&mut term, b"Prompt");
    assert_eq!(query.matches(&term, 2000).len(), 1);
    parser.advance(&mut term, b"\r\nnew prompt");
    assert_eq!(query.matches(&term, 2000).len(), 2);
}

fn assert_search_matches_regex(
    term: &Term<VoidListener>,
    query: &mut SearchQuery,
    literal: &str,
    cap: usize,
) {
    let start = Point::new(term.topmost_line(), Column(0));
    let end = Point::new(term.bottommost_line(), term.last_column());
    let mut regex = RegexSearch::new(&search_pattern(literal)).unwrap();
    let expected: Vec<_> = RegexIter::new(start, end, Direction::Right, term, &mut regex)
        .take(cap)
        .collect();
    let actual = query.matches(term, cap);
    assert_eq!(actual, expected, "literal {literal:?}, cap {cap}");
}

#[test]
fn search_matches_regex_ranges_on_unwrapped_ascii_rows() {
    let size = GridSize { cols: 40, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"TOP\r\n");
    for _ in 0..160 {
        parser.advance(&mut term, b"Error: [123] .? aaab aaaaa AA Aa\r\n");
    }
    parser.advance(&mut term, format!("{}LAST", "v".repeat(36)).as_bytes());

    for literal in [
        "TOP", "LAST", "T", "aa", "aaa", "AA", "Aa", "[123]", "?", "  ", " ",
    ] {
        let mut query = SearchQuery::new(literal).unwrap();
        for cap in [1, 2, 17, 2000] {
            assert_search_matches_regex(&term, &mut query, literal, cap);
        }
    }
    assert_eq!(search_count(&term, " "), 2000);
}

#[test]
fn search_ascii_history_before_a_unicode_prompt() {
    let size = GridSize { cols: 40, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    for _ in 0..160 {
        parser.advance(&mut term, b"task completed\r\n");
    }
    parser.advance(&mut term, "user ❯ ".as_bytes());
    let literal = "task";

    assert!(
        SearchQuery::ascii_matches(&term, literal, SearchOptions::default(), 1).is_some(),
        "a Unicode prompt must not disable the history fast path"
    );
    let mut query = SearchQuery::new(literal).unwrap();
    assert_search_matches_regex(&term, &mut query, literal, 1);
}

#[test]
fn search_preserves_regex_line_boundaries_on_two_column_grids() {
    let size = GridSize { cols: 2, lines: 4 };
    for (input, literal) in [("xx\r\naa", "aa"), ("字\r\nx\r\n", "  ")] {
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
        parser.advance(&mut term, input.as_bytes());
        let mut query = SearchQuery::new(literal).unwrap();
        assert_search_matches_regex(&term, &mut query, literal, 2000);
        assert!(query.matches(&term, 2000).is_empty());
    }
}

#[test]
fn search_preserves_whole_grid_regex_after_erasing_a_wrapped_wide_cell() {
    let size = GridSize { cols: 9, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, "aasabc  字\r\x1b[Kſ\r\ns".as_bytes());
    let mut query = SearchQuery::new("s").unwrap();

    assert_search_matches_regex(&term, &mut query, "s", 2000);
    let point = Point::new(Line(0), Column(2));
    assert_eq!(query.matches(&term, 2000), vec![point..=point]);
}

#[test]
fn search_matches_regex_ranges_across_mixed_scrollback() {
    let size = GridSize { cols: 40, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"TOP\r\n");
    for _ in 0..160 {
        parser.advance(
            &mut term,
            "INFO Error: [123] .? aaab aaaaa\r\nß K İ ſ Wide字zZ Kk kK\r\ne\u{301}? . AA Aa\r\n"
                .as_bytes(),
        );
        parser.advance(
            &mut term,
            format!(
                "{}abc字字\r\n{}字a\r\n{}softwrap\r\n{}soft\r\nwrap\r\n",
                "x".repeat(38),
                "y".repeat(39),
                "z".repeat(36),
                "w".repeat(36),
            )
            .as_bytes(),
        );
    }
    parser.advance(&mut term, format!("{}LAST", "v".repeat(36)).as_bytes());
    assert_eq!(term.grid()[term.topmost_line()][Column(0)].c, 'T');
    assert_eq!(
        term.grid()[term.bottommost_line()][term.last_column()].c,
        'T'
    );

    for literal in [
        "aa", "aaa", "AA", "Aa", "xabc", "bc字", "字a", "y字", "k", "K", "s", "S", "i", "z", "字",
        "?", ".", "[123]", "abc", "e\u{301}", "e", " ", "  ", " a", "softwrap", "never", "İ", "ß",
        "Ω", "TOP", "LAST", "T",
    ] {
        let mut query = SearchQuery::new(literal).unwrap();
        for cap in [0, 1, 2, 17, 2000] {
            assert_search_matches_regex(&term, &mut query, literal, cap);
        }
    }
    assert!(SearchQuery::new("").is_none());
    assert_eq!(search_count(&term, " "), 2000);
    assert_eq!(search_count(&term, "softwrap"), 160);
}

#[test]
fn search_matches_regex_after_output_and_resize() {
    let mut term = Term::new(
        Config::default(),
        &GridSize { cols: 16, lines: 3 },
        VoidListener,
    );
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    let mut query = SearchQuery::new("ks").unwrap();

    parser.advance(&mut term, b"KS              kS\r\nks\r\n");
    assert_search_matches_regex(&term, &mut query, "ks", 2000);

    parser.advance(&mut term, "Kſ\r\n123456789012345字kS".as_bytes());
    assert_search_matches_regex(&term, &mut query, "ks", 2000);

    term.resize(GridSize { cols: 5, lines: 4 });
    assert_search_matches_regex(&term, &mut query, "ks", 2000);

    term.resize(GridSize { cols: 20, lines: 2 });
    assert_search_matches_regex(&term, &mut query, "ks", 2000);
}

#[test]
fn detects_plain_links_and_strips_trailing_punctuation() {
    let size = GridSize { cols: 40, lines: 3 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"see https://example.com/docs).");

    let point = Point::new(Line(0), Column(8));
    let (uri, range) = link_at_in_term(&term, point).unwrap();
    assert_eq!(uri, "https://example.com/docs");
    assert!(range.contains(&point));
    assert_eq!(link_at_in_term(&term, Point::new(Line(0), Column(0))), None);
}

#[test]
fn detects_osc8_hyperlinks_across_their_cells() {
    let size = GridSize { cols: 20, lines: 2 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(
        &mut term,
        b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\",
    );

    let (uri, range) = link_at_in_term(&term, Point::new(Line(0), Column(1))).unwrap();
    assert_eq!(uri, "https://example.com");
    assert_eq!(*range.start(), Point::new(Line(0), Column(0)));
    assert_eq!(*range.end(), Point::new(Line(0), Column(3)));
}

#[test]
fn link_normalization_strips_punctuation_and_rejects_unsafe_schemes() {
    assert_eq!(
        normalize_link("https://example.com).").as_deref(),
        Some("https://example.com")
    );
    assert_eq!(
        normalize_link("www.example.com").as_deref(),
        Some("https://www.example.com")
    );
    assert_eq!(
        normalize_link("https://en.wikipedia.org/wiki/Foo_(bar)").as_deref(),
        Some("https://en.wikipedia.org/wiki/Foo_(bar)")
    );
    assert_eq!(normalize_link("file:///etc/passwd"), None);
    assert_eq!(
        normalize_link("mailto:dev@example.com").as_deref(),
        Some("mailto:dev@example.com")
    );
}

#[test]
fn restore_scrollback_ends_at_col_zero_with_visible_cursor_at_bottom() {
    let size = GridSize { cols: 40, lines: 6 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();

    restore_scrollback_into_term(
        &mut term,
        &mut parser,
        b"\x1b[31m\x1b[?25lfirst\r\npartial line without newline",
    );

    assert_eq!(term.grid().cursor.point.line.0, 2);
    assert_eq!(term.grid().cursor.point.column.0, 0);
    assert!(term.mode().contains(TermMode::SHOW_CURSOR));
    assert_eq!(term.grid().display_offset(), 0);
}

#[test]
fn growing_restored_term_preserves_unshared_scrollback_alignment_with_conpty() {
    let initial = GridSize {
        cols: 80,
        lines: 24,
    };
    let grown = GridSize {
        cols: 100,
        lines: 30,
    };
    let mut term = Term::new(Config::default(), &initial, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();

    let mut restored = String::new();
    for line in 1..=50 {
        restored.push_str(&format!("history line {line:02}\r\n"));
    }
    restore_scrollback_into_term(&mut term, &mut parser, restored.as_bytes());
    let mut unshared = term.grid().history_size();
    assert_eq!(unshared, 27);
    assert_eq!(term.grid().cursor.point.line.0, 23);

    resize_term_preserving_unshared_scrollback(&mut term, initial, grown, &mut unshared, true);
    assert_eq!(term.grid().cursor.point.line.0, 23);
    assert_eq!(term.grid().history_size(), 27);
    assert_eq!(unshared, 27);

    // Replay the exact VT sequence Windows ConPTY emits when growing 80x24 -> 100x30
    // after inheriting cursor row 24 with empty ConPTY scrollback.
    parser.advance(
        &mut term,
        b"\x1b[?25l\x1b[8;30;100t\x1b[K\r\n\x1b[K\r\n\x1b[K\r\n\x1b[K\r\n\x1b[K\r\n\x1b[K\r\n\x1b[K\x1b[24;1H\x1b[?25hPS C:\\> ",
    );

    let row_text = |line: i32| -> String {
        term.grid()[Line(line)]
            .into_iter()
            .map(|cell| cell.c)
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    assert_eq!(row_text(22), "history line 50");
    assert_eq!(row_text(23), "PS C:\\>");
    assert_eq!(term.grid().cursor.point.line.0, 23);
    assert_eq!(term.grid().cursor.point.column.0, 8);
}

#[test]
fn parses_file_line_col_formats_and_rejects_false_positives() {
    let parse = |line: &str, idx: usize| {
        links::parse_file_candidate_at(line, idx).map(|c| (c.path, c.line, c.col))
    };

    assert_eq!(
        parse(" --> src/app.rs:120:5", 8),
        Some(("src/app.rs".to_owned(), Some(120), Some(5)))
    );
    assert_eq!(
        parse("error in `src/main.rs:42`.", 15),
        Some(("src/main.rs".to_owned(), Some(42), None))
    );
    assert_eq!(
        parse(r"C:\repo\src\lib.rs:15:3", 10),
        Some((r"C:\repo\src\lib.rs".to_owned(), Some(15), Some(3)))
    );
    assert_eq!(
        parse("src/index.ts(42, 10): error TS2304", 5),
        Some(("src/index.ts".to_owned(), Some(42), Some(10)))
    );
    assert_eq!(
        parse(r#"  File "src/worker.py", line 88, in run"#, 12),
        Some(("src/worker.py".to_owned(), Some(88), None))
    );
    assert_eq!(
        parse("file:///tmp/demo.rs#L12C4", 10),
        Some(("/tmp/demo.rs".to_owned(), Some(12), Some(4)))
    );

    // False positives must be rejected.
    assert_eq!(parse("at 12:34:56 done", 5), None);
    assert_eq!(parse("listening on 127.0.0.1:8080", 16), None);
    assert_eq!(parse("std::fs::File", 4), None);
    assert_eq!(parse("version 1.2.3", 10), None);
}

#[test]
fn resolves_real_file_link_on_wrapped_terminal_line() {
    let dir = std::env::temp_dir().join(format!("f-term-link-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(dir.join("src"));
    let file_path = dir.join("src").join("sample_target.rs");
    std::fs::write(&file_path, "fn main() {}\n").unwrap();

    // Narrow 16-column terminal forces the path to wrap across two rows.
    let size = GridSize { cols: 16, lines: 4 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"see src/sample_target.rs:1:4 now");

    let mut cache = links::LinkStatCache::default();
    let clicked = Point::new(Line(1), Column(3));
    let (link, range) = links::link_at_in_term_with_context(
        &term,
        clicked,
        Some(&dir),
        None,
        true,
        Some(&mut cache),
    )
    .expect("wrapped file link should resolve");

    assert_eq!(
        link,
        TerminalLink::File {
            path: file_path.clone(),
            line: Some(1),
            col: Some(4),
        }
    );
    assert_eq!(*range.start(), Point::new(Line(0), Column(4)));
    assert_eq!(*range.end(), Point::new(Line(1), Column(11)));

    // Without detect_files, local paths are not reported.
    assert!(
        links::link_at_in_term_with_context(&term, clicked, Some(&dir), None, false, None)
            .is_none()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn search_options_support_case_whole_word_and_regex() {
    let size = GridSize { cols: 24, lines: 5 };
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(
        &mut term,
        b"Error error_code ERROR\r\ncode: 404 and 500\r\nwrapped_foo_bar_baz_end",
    );

    // Case-insensitive matches all 3 even when query contains uppercase.
    let mut q = SearchQuery::compile(
        "Error",
        SearchOptions {
            case_sensitive: false,
            whole_word: false,
            regex: false,
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(q.matches(&term, 100).len(), 3);

    // Case-sensitive matches exact casing only.
    let mut q = SearchQuery::compile(
        "Error",
        SearchOptions {
            case_sensitive: true,
            whole_word: false,
            regex: false,
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(q.matches(&term, 100).len(), 1);

    // Whole word skips `error_code` and matches only standalone `Error` and `ERROR`.
    let mut q = SearchQuery::compile(
        "error",
        SearchOptions {
            case_sensitive: false,
            whole_word: true,
            regex: false,
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(q.matches(&term, 100).len(), 2);

    // Regex mode with `\b` word boundary compiles cleanly and finds both 3-digit codes.
    let mut q = SearchQuery::compile(
        r"\b[45]\d{2}\b",
        SearchOptions {
            case_sensitive: false,
            whole_word: false,
            regex: true,
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(q.matches(&term, 100).len(), 2);

    // Invalid regex returns Err cleanly instead of panicking or silently returning 0.
    let err = SearchQuery::compile(
        "[unclosed",
        SearchOptions {
            case_sensitive: false,
            whole_word: false,
            regex: true,
        },
    );
    assert!(err.is_err());
}
