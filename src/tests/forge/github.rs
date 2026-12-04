use super::*;

#[test]
fn parses_github_pull_requests() {
    let body = r#"[
            {
                "number": 42,
                "title": "Add search",
                "user": { "login": "octocat" },
                "head": { "ref": "feat/search" },
                "base": { "ref": "main" },
                "draft": false,
                "web_url": "https://github.com/o/r/pull/42",
                "updated_at": "2026-11-22T10:00:00Z"
            },
            {
                "number": 7,
                "title": "Draft work",
                "user": null,
                "head": { "ref": "wip" },
                "base": { "ref": "main" },
                "draft": true
            }
        ]"#;

    let pulls = parse_list(body).unwrap();
    assert_eq!(pulls.len(), 2);
    assert_eq!(pulls[0].id, 42);
    assert_eq!(pulls[0].id_label(), "#42");
    assert_eq!(pulls[0].author, "octocat");
    assert_eq!(pulls[0].source_branch, "feat/search");
    assert_eq!(pulls[0].web_url, "https://github.com/o/r/pull/42");
    assert_eq!(pulls[1].author, "ghost");
    assert!(pulls[1].draft);
    assert_eq!(pulls[0].list_title(), "#42 Add search");
}

#[test]
fn serializes_and_parses_created_github_pr() {
    let req = CreateChangeRequest {
        title: "Add worktrees".into(),
        body: "Implements isolated worktrees".into(),
        source_branch: "agent/worktrees".into(),
        target_branch: "main".into(),
        draft: true,
    };
    let json = serialize_create_request(&req).unwrap();
    assert!(json.contains("\"head\":\"agent/worktrees\""));
    assert!(json.contains("\"base\":\"main\""));
    assert!(json.contains("\"draft\":true"));

    let resp = r#"{
        "number": 99,
        "title": "Add worktrees",
        "user": { "login": "dev" },
        "head": { "ref": "agent/worktrees" },
        "base": { "ref": "main" },
        "draft": true,
        "html_url": "https://github.com/o/r/pull/99",
        "updated_at": "2026-12-04T10:00:00Z"
    }"#;
    let created = parse_single(resp).unwrap();
    assert_eq!(created.id, 99);
    assert_eq!(created.web_url, "https://github.com/o/r/pull/99");
}
