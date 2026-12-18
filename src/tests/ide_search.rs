use super::*;

#[test]
fn fuzzy_score_prioritizes_filename_and_boundaries() {
    let files = vec![
        "src/render/quads.rs".to_owned(),
        "src/ide_window.rs".to_owned(),
        "docs/en/shortcuts.md".to_owned(),
        "src/tests/ide_window.rs".to_owned(),
        "src/ide_mode.rs".to_owned(),
    ];

    let ranked = rank_files(&files, "idew", 5);
    assert_eq!(ranked.first().copied(), Some("src/ide_window.rs"));
    assert!(ranked.contains(&"src/tests/ide_window.rs"));
    assert!(!ranked.contains(&"src/render/quads.rs"));
}

#[test]
fn find_in_lines_returns_character_columns_case_insensitively() {
    let lines = vec![
        "let café = \"Hello WORLD\";".to_owned(),
        "world + World".to_owned(),
    ];

    let matches = find_in_lines(&lines, "world", false);
    assert_eq!(matches.len(), 3);
    assert_eq!(matches[0].row, 0);
    assert_eq!(matches[0].col_start, 18);
    assert_eq!(matches[0].col_end, 23);
    assert_eq!(matches[1].row, 1);
    assert_eq!(matches[1].col_start, 0);
    assert_eq!(matches[2].col_start, 8);

    let sensitive = find_in_lines(&lines, "World", true);
    assert_eq!(sensitive.len(), 1);
    assert_eq!(sensitive[0].row, 1);
    assert_eq!(sensitive[0].col_start, 8);
}

#[test]
fn parse_vimgrep_output_extracts_paths_lines_and_previews() {
    let root = Path::new("/tmp/project");
    let raw = "./src/main.rs:42:9:    fn main() {\nsrc/lib.rs:10:1:pub mod ide;\n";
    let parsed = parse_vimgrep_output(root, raw, 20);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].rel_path, "src/main.rs");
    assert_eq!(parsed[0].line, 42);
    assert_eq!(parsed[0].col, 9);
    assert_eq!(parsed[0].preview, "fn main() {");
    assert_eq!(parsed[1].rel_path, "src/lib.rs");
    assert_eq!(parsed[1].line, 10);
}

#[test]
fn line_comment_prefix_matches_common_languages() {
    assert_eq!(line_comment_prefix(Path::new("main.rs")), "//");
    assert_eq!(line_comment_prefix(Path::new("app.tsx")), "//");
    assert_eq!(line_comment_prefix(Path::new("script.py")), "#");
    assert_eq!(line_comment_prefix(Path::new("Cargo.toml")), "#");
    assert_eq!(line_comment_prefix(Path::new("query.sql")), "--");
    assert_eq!(
        comment_style(Path::new("page.html")),
        CommentStyle::Block("<!--", "-->")
    );
    assert_eq!(
        comment_style(Path::new("styles.css")),
        CommentStyle::Block("/*", "*/")
    );
}

#[test]
fn regex_whole_word_glob_and_project_replace() {
    let lines = vec![
        "fn foo_bar() { let foo = 123; }".to_owned(),
        "const FOO = 456;".to_owned(),
    ];

    let whole = find_in_lines_opts(
        &lines,
        "foo",
        &SearchOptions {
            case_sensitive: false,
            whole_word: true,
            regex: false,
            file_filter: String::new(),
        },
    )
    .expect("whole word");
    assert_eq!(whole.len(), 2); // matches `foo` and `FOO`, skips `foo_bar`

    let rx = find_in_lines_opts(
        &lines,
        r"\d{3}",
        &SearchOptions {
            case_sensitive: true,
            whole_word: false,
            regex: true,
            file_filter: String::new(),
        },
    )
    .expect("regex");
    assert_eq!(rx.len(), 2);
    let single = find_in_line_opts(
        &lines[0],
        r"\d{3}",
        &SearchOptions {
            regex: true,
            ..SearchOptions::default()
        },
    )
    .expect("single line regex");
    assert_eq!(single.len(), 1);

    assert!(
        find_in_lines_opts(
            &lines,
            "[invalid",
            &SearchOptions {
                regex: true,
                ..SearchOptions::default()
            }
        )
        .is_err()
    );

    let (inc, exc) = parse_file_globs("*.rs, !tests/*");
    assert!(path_matches_globs("src/main.rs", &inc, &exc));
    assert!(!path_matches_globs("tests/foo.rs", &inc, &exc));
    assert!(!path_matches_globs("src/main.ts", &inc, &exc));

    // Replace in project on temp dir
    let dir = std::env::temp_dir().join(format!("f-terminal-proj-repl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("src/a.rs"),
        "let old_val = 1;\nlet old_val_2 = 2;\n",
    )
    .unwrap();
    std::fs::write(dir.join("tests/t.rs"), "let old_val = 9;\n").unwrap();

    let found = search_project(&dir, "old_val", true, 50).expect("search_project");
    assert_eq!(found.len(), 3);

    let report = replace_in_project(
        &dir,
        "old_val",
        "new_val",
        &SearchOptions {
            case_sensitive: true,
            whole_word: true,
            regex: false,
            file_filter: "*.rs, !tests/*".to_owned(),
        },
    )
    .expect("replace in project");
    assert_eq!(report.files_changed, 1);
    assert_eq!(report.replacements, 1);
    let src_after = std::fs::read_to_string(dir.join("src/a.rs")).unwrap();
    assert!(src_after.contains("let new_val = 1;"));
    assert!(src_after.contains("let old_val_2 = 2;"));
    let test_after = std::fs::read_to_string(dir.join("tests/t.rs")).unwrap();
    assert!(test_after.contains("let old_val = 9;"));
    let _ = std::fs::remove_dir_all(&dir);
}
