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
fn highlights_jsx_with_the_javascript_grammar() {
    let highlighter = Highlighter::new();
    let lines = vec![
        "const view = <div className=\"app\">{items.map((item) => item.name)}</div>;".to_owned(),
    ];
    let javascript = highlighter.highlight(Path::new("sample.js"), &lines);

    for extension in ["jsx", "mjs", "cjs", "ts", "tsx"] {
        let path = PathBuf::from(format!("sample.{extension}"));
        assert_eq!(
            highlighter.highlight(&path, &lines),
            javascript,
            "{extension} should use the JavaScript grammar"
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
