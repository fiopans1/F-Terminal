use super::*;

#[test]
fn highlights_rust_code() {
    let highlighter = Highlighter::new();
    let lines = vec!["fn main() {".to_owned(), "    let x = 1;".to_owned()];
    let spans = highlighter.highlight(Path::new("sample.rs"), &lines);

    assert_eq!(spans.len(), 2);
    assert!(!spans[0].is_empty());
    assert!(
        spans[0]
            .iter()
            .any(|span| span.color != Rgb { r: 0, g: 0, b: 0 })
    );
}

#[test]
fn highlights_js_variants_and_dedicated_ts_tsx_grammars() {
    let highlighter = Highlighter::new();
    let lines = vec![
        "const view = <div className=\"app\">{items.map((item) => item.name)}</div>;".to_owned(),
    ];
    let javascript = highlighter.highlight(Path::new("sample.js"), &lines);

    for extension in ["mjs", "cjs"] {
        let path = PathBuf::from(format!("sample.{extension}"));
        assert_eq!(
            highlighter.highlight(&path, &lines),
            javascript,
            "{extension} should use the JavaScript grammar"
        );
    }

    for extension in ["ts", "tsx", "jsx"] {
        let path = PathBuf::from(format!("sample.{extension}"));
        let name = highlighter.language_name(&path);
        assert_ne!(
            name, "Plain Text",
            "{extension} should resolve a dedicated grammar"
        );
        let spans = highlighter.highlight(&path, &lines);
        assert!(
            !spans[0].is_empty(),
            "{extension} should produce colored spans"
        );
    }
}

#[test]
fn highlights_python_without_bleeding_comments() {
    let highlighter = Highlighter::new();
    for extension in ["py", "py3", "pyw", "pyi"] {
        let path = PathBuf::from(format!("sample.{extension}"));
        assert_eq!(
            highlighter.syntax_for(&path).name,
            "Python",
            "{extension} should use the Python grammar"
        );
    }

    let lines = vec!["value = 1  # a comment".to_owned(), "other = 2".to_owned()];
    let spans = highlighter.highlight(Path::new("sample.py"), &lines);

    assert_eq!(
        spans[0].last().map(|span| span.range.end),
        Some(lines[0].len()),
        "highlighted spans should cover the whole line: {spans:?}"
    );

    let comment_start = lines[0].find('#').unwrap();
    let comment_color = spans[0]
        .iter()
        .find(|span| span.range.contains(&comment_start))
        .expect("comment span")
        .color;
    let next_line_colors: std::collections::HashSet<_> = spans[1]
        .iter()
        .map(|span| (span.color.r, span.color.g, span.color.b))
        .collect();

    assert!(
        next_line_colors.len() > 1
            && !next_line_colors.contains(&(comment_color.r, comment_color.g, comment_color.b)),
        "the comment should end at the newline: {spans:?}"
    );
}

#[test]
fn highlights_json_variants_as_json() {
    let highlighter = Highlighter::new();
    let lines = vec![r#"{"name": "f-terminal", "version": 1}"#.to_owned()];
    let json = highlighter.highlight(Path::new("sample.json"), &lines);

    for extension in ["jsonc", "json5"] {
        let path = PathBuf::from(format!("sample.{extension}"));
        assert_eq!(highlighter.highlight(&path, &lines), json);
    }
}

#[test]
fn all_bundled_modern_grammars_load_and_resolve_non_plain_text() {
    let highlighter = Highlighter::new();
    let sample_files = [
        "app.ts",
        "App.tsx",
        "Cargo.toml",
        "Dockerfile",
        "Component.vue",
        "Widget.svelte",
        "Page.astro",
        "Main.kt",
        "build.zig",
        "infra.tf",
        "deploy.ps1",
        "config.fish",
        "schema.graphql",
        "theme.scss",
        "shader.wgsl",
        "messages.proto",
        "flake.nix",
        "schema.prisma",
        "main.dart",
        "App.swift",
        "server.ex",
        ".env",
        "CMakeLists.txt",
        "justfile",
    ];
    for name in sample_files {
        let lang = highlighter.language_name(Path::new(name));
        assert_ne!(
            lang, "Plain Text",
            "expected dedicated bundled grammar for {name}"
        );
    }
}

#[test]
fn dynamic_theme_adapts_syntax_colors_and_skips_pathological_lines() {
    let highlighter = Highlighter::new();
    let lines = vec![
        "fn greet() { let s = \"hello\"; }".to_owned(),
        "x".repeat(12_000),
        "let after = 42;".to_owned(),
    ];
    let dark = highlighter.highlight_with_theme(Path::new("demo.rs"), &lines, &Theme::dracula());
    let alt =
        highlighter.highlight_with_theme(Path::new("demo.rs"), &lines, &Theme::gruvbox_dark());

    assert_eq!(dark.len(), 3);
    assert!(!dark[0].is_empty());
    assert!(dark[1].is_empty(), "lines > 8KB should be skipped cleanly");
    assert!(
        !dark[2].is_empty(),
        "subsequent lines should still highlight"
    );
    assert_ne!(
        dark[0], alt[0],
        "syntax palette should adapt to different F-Terminal themes"
    );
}
