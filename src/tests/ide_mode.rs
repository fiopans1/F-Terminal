use super::*;

fn empty_state() -> AgentIdeState {
    AgentIdeState {
        store: TaskStore::default(),
        filter: TaskFilter::All,
        scroll: 0,
        right_panel_open: true,
        right_tab: IdeRightTab::Files,
        files_scroll: 0,
        new_task: NewTaskModal::default(),
        git_pr: GitPrModal::default(),
        diff_comment: None,
        notice: None,
        busy: false,
        delete_armed: None,
        last_layout: IdeLayout::default(),
    }
}

#[test]
fn diff_comment_formats_with_and_without_line_number() {
    let with_line = DiffCommentPopover {
        file_path: "src/app.rs".into(),
        line_number: Some(42),
        end_line: None,
        snippet: None,
        draft: "Handle empty input".into(),
    };
    assert_eq!(
        with_line.format_prompt(),
        "Regarding src/app.rs:42: Handle empty input\n"
    );

    let without_line = DiffCommentPopover {
        file_path: "src/tasks.rs".into(),
        line_number: None,
        end_line: None,
        snippet: None,
        draft: "Add doc comments".into(),
    };
    assert_eq!(
        without_line.format_prompt(),
        "Regarding src/tasks.rs: Add doc comments\n"
    );

    let with_range_snippet = DiffCommentPopover {
        file_path: "src/editor.rs".into(),
        line_number: Some(10),
        end_line: Some(12),
        snippet: Some("fn foo() {}\n".into()),
        draft: "Optimize this".into(),
    };
    assert_eq!(
        with_range_snippet.format_prompt(),
        "Regarding src/editor.rs:10-12: Optimize this\n```\nfn foo() {}\n```\n"
    );
}

#[test]
fn compute_layout_places_sidebar_right_panel_and_task_rows() {
    let mut state = empty_state();
    state.store.insert(AgentTask {
        id: "task-1".into(),
        title: "Refactor auth".into(),
        repo_root: PathBuf::from("/tmp/repo"),
        worktree_path: PathBuf::from("/tmp/wt/refactor-auth"),
        branch: "agent/refactor-auth".into(),
        base_branch: "main".into(),
        ..AgentTask::default()
    });

    let layout = compute_layout(
        Rect::new(0.0, 38.0, 240.0, 700.0),
        Some(Rect::new(1000.0, 38.0, 280.0, 700.0)),
        Rect::new(0.0, 0.0, 1280.0, 764.0),
        &state,
        &HashMap::new(),
        &[],
        1.0,
    );

    assert_eq!(layout.task_rows.len(), 1);
    assert_eq!(layout.task_rows[0].task_id, "task-1");
    assert!(layout.right_panel.is_some());
    assert!(layout.right_body.height > 100.0);
}

#[test]
fn modal_defaults_to_direct_folder_and_cycles_all_three_fields() {
    let mut state = empty_state();
    let agents = vec![
        InstalledAgent {
            kind: AgentKind::Antigravity,
            command: "agy".into(),
            installed: true,
        },
        InstalledAgent {
            kind: AgentKind::Codex,
            command: "codex".into(),
            installed: true,
        },
    ];
    state.new_task.open_for(
        PathBuf::from("/tmp/repo"),
        Some("main".into()),
        agents,
        "codex",
    );
    assert_eq!(state.new_task.agent_kind(), AgentKind::Codex);
    assert!(!state.new_task.use_worktree);
    assert!(state.new_task.is_git_repo);

    handle_modal_key(
        &mut state,
        PhysicalKey::Code(KeyCode::KeyA),
        &Key::Character("Fix".into()),
        Some("Fix"),
    );
    assert_eq!(state.new_task.title, "Fix");

    handle_modal_key(
        &mut state,
        PhysicalKey::Code(KeyCode::Tab),
        &Key::Named(NamedKey::Tab),
        None,
    );
    assert_eq!(state.new_task.active_field, NewTaskField::Directory);

    handle_modal_key(
        &mut state,
        PhysicalKey::Code(KeyCode::Tab),
        &Key::Named(NamedKey::Tab),
        None,
    );
    assert_eq!(state.new_task.active_field, NewTaskField::Prompt);

    let action = handle_modal_key(
        &mut state,
        PhysicalKey::Code(KeyCode::Enter),
        &Key::Named(NamedKey::Enter),
        None,
    );
    assert_eq!(action, Some(IdeAction::SubmitNewTask));
}

#[test]
fn files_tree_clamps_scroll_and_keeps_deep_labels_readable() {
    let mut state = empty_state();
    state.files_scroll = 500;
    let rows: Vec<FileRow> = (0..40)
        .map(|i| FileRow {
            path: PathBuf::from(format!("/repo/d{i}/InvoiceService.java")),
            name: format!("InvoiceService{i}.java"),
            depth: i,
            is_dir: false,
            expanded: false,
        })
        .collect();

    let layout = compute_layout(
        Rect::new(0.0, 38.0, 240.0, 400.0),
        Some(Rect::new(1000.0, 38.0, 280.0, 400.0)),
        Rect::new(0.0, 0.0, 1280.0, 464.0),
        &state,
        &HashMap::new(),
        &rows,
        1.0,
    );

    assert!(
        !layout.right_file_rows.is_empty(),
        "overshooting files_scroll must clamp to the tail instead of rendering empty"
    );
    assert_eq!(
        layout.right_file_rows.last().map(|h| h.index),
        Some(rows.len() - 1)
    );

    let mut quads = Vec::new();
    let mut labels = Vec::new();
    draw_sidebars(
        &mut quads,
        &mut labels,
        &layout,
        &state,
        &HashMap::new(),
        &rows,
        &HashMap::new(),
        None,
        &Theme::foundry(),
        13.0,
        1.0,
        (0.0, 0.0),
    );

    let deepest = labels
        .iter()
        .find(|l| l.text.contains("InvoiceService39.java"))
        .expect("deepest filename should be rendered");
    assert!(
        deepest.width >= 100.0,
        "deeply nested filename must remain readable, got width {}",
        deepest.width
    );
}
