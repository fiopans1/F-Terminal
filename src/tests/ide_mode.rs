use super::*;

fn empty_state() -> AgentIdeState {
    AgentIdeState {
        store: TaskStore::default(),
        filter: TaskFilter::All,
        scroll: 0,
        right_panel_open: true,
        right_tab: IdeRightTab::Files,
        right_panel_width: IDE_RIGHT_PANEL_DEFAULT_WIDTH,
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
        draft: "Handle empty input".into(),
    };
    assert_eq!(
        with_line.format_prompt(),
        "Regarding src/app.rs:42: Handle empty input\n"
    );

    let without_line = DiffCommentPopover {
        file_path: "src/tasks.rs".into(),
        line_number: None,
        draft: "Add doc comments".into(),
    };
    assert_eq!(
        without_line.format_prompt(),
        "Regarding src/tasks.rs: Add doc comments\n"
    );
}

#[test]
fn compute_layout_places_sidebar_topbar_right_panel_and_task_rows() {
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
        Rect::new(0.0, 32.0, 260.0, 700.0),
        Rect::new(260.0, 32.0, 1020.0, 40.0),
        Some(Rect::new(900.0, 72.0, 380.0, 660.0)),
        Rect::new(0.0, 0.0, 1280.0, 732.0),
        &state,
        &AgentSnapshot::default(),
        &[],
        1.0,
    );

    assert_eq!(layout.task_rows.len(), 1);
    assert_eq!(layout.task_rows[0].task_id, "task-1");
    assert!(layout.btn_exit.right() <= layout.topbar.right());
    assert!(layout.btn_yes.x >= layout.topbar.x);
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
        Some((PathBuf::from("/tmp/repo"), "main".into())),
        agents,
        "codex",
    );
    assert_eq!(state.new_task.agent_kind(), AgentKind::Codex);
    // Worktree is strictly optional (defaults to Folder direct mode).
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
