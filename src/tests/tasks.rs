use super::*;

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
