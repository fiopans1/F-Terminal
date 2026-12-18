use std::path::PathBuf;

use super::*;

#[test]
fn roundtrip_saves_and_loads_workspace_tabs_and_layout() {
    let dir = std::env::temp_dir().join(format!("f-term-ide-sess-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("ide-session.json");

    let mut state = IdeSessionState {
        left_width_logical: Some(260.0),
        right_width_logical: Some(320.0),
        right_panel_open: Some(true),
        word_wrap: Some(true),
        follow_agent: Some(true),
        ..IdeSessionState::default()
    };
    state.set_right_tab(IdeRightTab::Search);
    state.set_workspace(
        Path::new("/repo/project"),
        SavedWorkspaceSession {
            tabs: vec![SavedIdeTab {
                path: PathBuf::from("/repo/project/src/main.rs"),
                cursor_row: 12,
                cursor_col: 4,
                scroll_row: 5,
                scroll_col: 0,
                view_mode: "source".to_owned(),
            }],
            active_path: Some(PathBuf::from("/repo/project/src/main.rs")),
            split_path: Some(PathBuf::from("/repo/project/Cargo.toml")),
            split_agent: false,
        },
    );

    state.save_to(&path).expect("save session");
    let loaded = IdeSessionState::load_from(&path);
    assert_eq!(loaded, state);
    assert_eq!(loaded.right_tab_enum(), Some(IdeRightTab::Search));
    let ws = loaded
        .workspace(Path::new("/repo/project"))
        .expect("workspace present");
    assert_eq!(ws.tabs.len(), 1);
    assert_eq!(ws.tabs[0].cursor_row, 12);
    assert_eq!(
        ws.split_path,
        Some(PathBuf::from("/repo/project/Cargo.toml"))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn load_missing_or_corrupt_returns_default() {
    let dir = std::env::temp_dir().join(format!("f-term-ide-sess-bad-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("broken.json");
    fs::write(&path, "{not valid json").unwrap();
    assert_eq!(
        IdeSessionState::load_from(&path),
        IdeSessionState::default()
    );
    let _ = fs::remove_dir_all(&dir);
}
