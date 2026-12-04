use super::*;
use crate::agents::{AgentId, AgentSource, AgentState};

fn sample_task(id: &str, wt: PathBuf, pane: Option<PaneId>) -> AgentTask {
    AgentTask {
        id: id.to_owned(),
        title: "Fix login".to_owned(),
        prompt: Some("Fix the OAuth callback".to_owned()),
        repo_root: PathBuf::from("/tmp/demo-repo"),
        worktree_path: wt,
        branch: "agent/fix-login".to_owned(),
        base_branch: "main".to_owned(),
        agent_kind: "claude".to_owned(),
        uses_worktree: true,
        status: TaskStatus::Active,
        pr_url: None,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
        pane_id: pane,
        aux_pane_id: None,
    }
}

#[test]
fn save_and_load_round_trip_and_reconciles_missing_worktrees() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("f-terminal-tasks-{}-{unique}", std::process::id()));
    let existing_wt = dir.join("wt-exists");
    let missing_wt = dir.join("wt-missing");
    fs::create_dir_all(&existing_wt).unwrap();

    let mut store = TaskStore::default();
    store.insert(sample_task("t-missing", missing_wt, None));
    store.insert(sample_task("t-ok", existing_wt.clone(), Some(PaneId(7))));

    let path = dir.join("tasks.json");
    store.save_to(&path).unwrap();

    let loaded = TaskStore::load_from(&path);
    assert_eq!(loaded.tasks.len(), 1);
    assert_eq!(loaded.tasks[0].id, "t-ok");
    // Runtime pane_id is not persisted.
    assert_eq!(loaded.tasks[0].pane_id, None);
    assert_eq!(loaded.active_task_id.as_deref(), Some("t-ok"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn matches_agent_row_by_pane_then_worktree_cwd() {
    let wt = PathBuf::from("/tmp/worktrees/repo/fix-login");
    let task_with_pane = sample_task("t1", wt.clone(), Some(PaneId(42)));
    let task_without_pane = sample_task("t2", wt.clone(), None);

    let row = AgentRow {
        id: AgentId::Terminal {
            pane: PaneId(42),
            record: String::new(),
        },
        kind: AgentKind::ClaudeCode,
        state: AgentState::Working,
        message: Some("Editing auth.rs".into()),
        title: None,
        cwd: Some(wt.join("src")),
        pane: Some(PaneId(42)),
        tab_title: None,
        pane_label: None,
        pid: Some(1234),
        started: 0,
        progress: None,
        source: AgentSource::Protocol,
        subagents: Vec::new(),
        seen: false,
        memory_bytes: None,
        cpu_tenths: None,
        child_processes: 0,
        command: None,
        git_branch: Some("agent/fix-login".into()),
        git_diff: Some((10, 2)),
        last_output: None,
        preview_lines: Vec::new(),
    };

    let snapshot = AgentSnapshot {
        rows: vec![row],
        generated: None,
    };

    assert!(match_agent_row(&task_with_pane, &snapshot).is_some());
    assert!(match_agent_row(&task_without_pane, &snapshot).is_some());
}
