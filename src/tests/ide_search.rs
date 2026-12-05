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
}
