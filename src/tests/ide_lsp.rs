use super::*;
use serde_json::json;
use std::io::Cursor;

#[test]
fn lsp_framing_roundtrips_utf8_messages() {
    let msg1 = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "textDocument/hover",
        "params": { "note": "café 🚀" }
    });
    let msg2 = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "result": null
    });

    let mut wire = Vec::new();
    write_lsp_message(&mut wire, &msg1).expect("write msg1");
    write_lsp_message(&mut wire, &msg2).expect("write msg2");

    let mut reader = BufReader::new(Cursor::new(wire));
    let decoded1 = read_lsp_message(&mut reader)
        .expect("read1")
        .expect("some1");
    let decoded2 = read_lsp_message(&mut reader)
        .expect("read2")
        .expect("some2");
    let eof = read_lsp_message(&mut reader).expect("read eof");

    assert_eq!(decoded1, msg1);
    assert_eq!(decoded2, msg2);
    assert!(eof.is_none());
}

#[test]
fn uri_and_path_roundtrip_handles_spaces() {
    let dir = std::env::temp_dir().join("f terminal lsp test");
    let path = dir.join("my file.rs");
    let uri = path_to_uri(&path);
    assert!(uri.starts_with("file:///"));
    assert!(uri.contains("%20"));
    let back = uri_to_path(&uri).expect("uri back to path");
    assert_eq!(
        back.file_name().and_then(|n| n.to_str()),
        Some("my file.rs")
    );
}

#[test]
fn parses_diagnostics_locations_hover_completions_and_symbols() {
    let diag_json = json!([
        {
            "severity": 1,
            "range": { "start": { "line": 4, "character": 2 }, "end": { "line": 4, "character": 10 } },
            "message": "mismatched types",
            "source": "rustc"
        },
        {
            "severity": 2,
            "range": { "start": { "line": 8, "character": 0 }, "end": { "line": 8, "character": 5 } },
            "message": "unused variable"
        }
    ]);
    let diags = parse_diagnostics(Some(&diag_json));
    assert_eq!(diags.len(), 2);
    assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
    assert_eq!(
        (diags[0].row, diags[0].col_start, diags[0].col_end),
        (4, 2, 10)
    );
    assert_eq!(diags[1].severity, DiagnosticSeverity::Warning);

    let loc_json = json!([
        {
            "uri": "file:///tmp/demo.rs",
            "range": { "start": { "line": 12, "character": 4 }, "end": { "line": 12, "character": 9 } }
        }
    ]);
    let locs = parse_locations(Some(&loc_json));
    assert_eq!(locs.len(), 1);
    assert_eq!((locs[0].row, locs[0].col), (12, 4));

    let hover_json = json!({
        "contents": { "kind": "markdown", "value": "```rust\nfn foo() -> usize\n```" }
    });
    let hover = parse_hover(Some(&hover_json)).expect("hover");
    assert!(hover.contains("fn foo() -> usize"));

    let comp_json = json!({
        "isIncomplete": false,
        "items": [
            { "label": "println!", "kind": 15, "detail": "macro" },
            { "label": "push", "insertText": "push($1)", "kind": 2 }
        ]
    });
    let comps = parse_completions(Some(&comp_json));
    assert_eq!(comps.len(), 2);
    assert_eq!(comps[0].label, "println!");
    assert_eq!(comps[1].label, "push");

    let syms_json = json!([
        {
            "name": "Server",
            "kind": 23,
            "selectionRange": { "start": { "line": 3, "character": 11 }, "end": { "line": 3, "character": 17 } },
            "children": [
                {
                    "name": "start",
                    "kind": 6,
                    "selectionRange": { "start": { "line": 5, "character": 11 }, "end": { "line": 5, "character": 16 } }
                }
            ]
        }
    ]);
    let syms = parse_document_symbols(Some(&syms_json));
    assert_eq!(syms.len(), 2);
    assert_eq!(syms[0].name, "Server");
    assert_eq!(syms[1].name, "start");
    assert_eq!(syms[1].container.as_deref(), Some("Server"));
}

#[test]
fn parses_workspace_edit_and_applies_text_edits() {
    let edit_json = json!({
        "changes": {
            "file:///tmp/app.rs": [
                {
                    "range": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 6 } },
                    "newText": "bar"
                },
                {
                    "range": { "start": { "line": 0, "character": 11 }, "end": { "line": 0, "character": 14 } },
                    "newText": "bar"
                }
            ]
        }
    });
    let ws = parse_workspace_edit(Some(&edit_json));
    assert_eq!(ws.changes.len(), 1);
    let edits = ws.changes.values().next().expect("edits");

    let mut lines = vec!["fn foo() { foo(); }".to_owned()];
    let applied = apply_text_edits_to_lines(&mut lines, edits);
    assert_eq!(applied, 2);
    assert_eq!(lines[0], "fn bar() { bar(); }");
}

#[test]
fn maps_extensions_to_lsp_languages() {
    assert_eq!(
        language_for_path(Path::new("lib.rs")),
        Some(("rust", "rust"))
    );
    assert_eq!(
        language_for_path(Path::new("App.tsx")),
        Some(("typescript", "typescriptreact"))
    );
    assert_eq!(
        language_for_path(Path::new("main.py")),
        Some(("python", "python"))
    );
    assert_eq!(language_for_path(Path::new("srv.go")), Some(("go", "go")));
    assert_eq!(language_for_path(Path::new("notes.unknown")), None);
}
