use super::*;

#[test]
fn terminal_content_rect_applies_padding_and_minimum_size() {
    let pane = Rect::new(100.0, 40.0, 800.0, 600.0);
    let content = terminal_content_rect(pane, 10.0);
    assert_eq!(content.x, 110.0);
    assert_eq!(content.y, 44.0);
    assert_eq!(content.width, 780.0);
    assert_eq!(content.height, 592.0);

    let tiny = terminal_content_rect(Rect::new(0.0, 0.0, 4.0, 4.0), 10.0);
    assert_eq!(tiny.width, 1.0);
    assert_eq!(tiny.height, 1.0);
}

#[test]
fn pixel_to_terminal_cell_maps_clicks_and_clamps_padding_edges() {
    let content = Rect::new(200.0, 50.0, 800.0, 400.0);
    let grid = GridSize {
        cols: 80,
        lines: 20,
    };
    let metrics = CellMetrics {
        width: 10.0,
        height: 20.0,
    };

    // Click inside the top/left 4px padding still hits cell (0, 0) (e.g. TUI top tabs).
    assert_eq!(
        pixel_to_terminal_cell(content, grid, metrics, 196.0, 47.0),
        Some((0, 0))
    );
    // Interior click maps to exact (col, row).
    assert_eq!(
        pixel_to_terminal_cell(content, grid, metrics, 255.0, 115.0),
        Some((5, 3))
    );
    // Past bottom-right edge clamps to the last valid cell.
    assert_eq!(
        pixel_to_terminal_cell(content, grid, metrics, 1500.0, 900.0),
        Some((79, 19))
    );
    // Empty grid returns None.
    assert_eq!(
        pixel_to_terminal_cell(
            content,
            GridSize { cols: 0, lines: 20 },
            metrics,
            250.0,
            100.0
        ),
        None
    );
}

#[test]
fn sgr_mouse_reports_encode_click_release_and_wheel_for_tui_apps() {
    let mode = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
    let press = input::encode_mouse(
        input::MouseReport::Press(MouseButton::Left),
        12,
        0,
        ModifiersState::empty(),
        mode,
    );
    assert_eq!(press.as_deref(), Some(b"\x1b[<0;13;1M".as_slice()));

    let release = input::encode_mouse(
        input::MouseReport::Release(MouseButton::Left),
        12,
        0,
        ModifiersState::empty(),
        mode,
    );
    assert_eq!(release.as_deref(), Some(b"\x1b[<0;13;1m".as_slice()));

    let wheel = input::encode_mouse(
        input::MouseReport::Wheel { up: true },
        12,
        5,
        ModifiersState::empty(),
        mode,
    );
    assert_eq!(wheel.as_deref(), Some(b"\x1b[<64;13;6M".as_slice()));
}

#[test]
fn fast_git_branch_reads_regular_repo_and_worktree_heads() {
    let base =
        std::env::temp_dir().join(format!("f-terminal-ide-branch-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    let sub = repo.join("src").join("nested");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        repo.join(".git").join("HEAD"),
        "ref: refs/heads/feat/fast\n",
    )
    .unwrap();

    assert_eq!(fast_git_branch(&sub).as_deref(), Some("feat/fast"));

    // Linked worktree with `.git` file pointing to gitdir.
    let wt = base.join("wt");
    let wt_gitdir = repo.join(".git").join("worktrees").join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(&wt_gitdir).unwrap();
    std::fs::write(
        wt.join(".git"),
        format!("gitdir: {}\n", wt_gitdir.display()),
    )
    .unwrap();
    std::fs::write(wt_gitdir.join("HEAD"), "ref: refs/heads/agent/wt-test\n").unwrap();

    assert_eq!(fast_git_branch(&wt).as_deref(), Some("agent/wt-test"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tab_strip_scrolls_clips_and_auto_reveals_active_tab() {
    let widths = vec![140.0; 8];

    // Enough room for 2 tabs: no overflow, no scroll chevrons.
    let fits = compute_tab_strip(
        &widths[..2],
        8.0,
        500.0,
        8.0,
        30.0,
        7.0,
        24.0,
        1.0,
        0.0,
        0,
        false,
    );
    assert_eq!(fits.max_scroll, 0.0);
    assert_eq!(fits.btn_left.width, 0.0);
    assert_eq!(fits.hits.len(), 2);

    // 8 tabs inside 400px: overflows with scroll chevrons, and all hits clip inside strip.
    let overflow = compute_tab_strip(
        &widths, 8.0, 408.0, 8.0, 30.0, 7.0, 24.0, 1.0, 0.0, 0, false,
    );
    assert!(overflow.max_scroll > 0.0);
    assert!(overflow.btn_left.width > 0.0);
    assert!(overflow.btn_right.width > 0.0);
    assert!(overflow.hits.iter().all(|h| {
        h.rect.x >= overflow.strip.x - 0.01 && h.rect.right() <= overflow.strip.right() + 0.01
    }));
    assert!(!overflow.hits.iter().any(|h| h.index == 7));

    // Auto-revealing the last tab (index 7) scrolls to the right end and brings it into view.
    let revealed = compute_tab_strip(&widths, 8.0, 408.0, 8.0, 30.0, 7.0, 24.0, 1.0, 0.0, 7, true);
    assert!((revealed.scroll_x - revealed.max_scroll).abs() < 0.01);
    assert!(revealed.hits.iter().any(|h| h.index == 7));
    assert!(!revealed.hits.iter().any(|h| h.index == 0));

    // Auto-revealing the first tab scrolls back to 0.
    let back = compute_tab_strip(
        &widths,
        8.0,
        408.0,
        8.0,
        30.0,
        7.0,
        24.0,
        1.0,
        revealed.scroll_x,
        0,
        true,
    );
    assert_eq!(back.scroll_x, 0.0);
    assert!(back.hits.iter().any(|h| h.index == 0));
}

#[test]
fn definition_picker_keeps_selection_within_visible_window() {
    let mut picker = DefinitionPickerModal {
        symbol: "render".to_owned(),
        origin: NavLocation {
            path: PathBuf::from("a.ts"),
            row: 0,
            col: 0,
        },
        candidates: Vec::new(),
        selected: 0,
        scroll: 0,
    };

    picker.selected = 7;
    keep_picker_selection_visible(&mut picker, 4);
    assert_eq!(picker.scroll, 4);

    picker.selected = 2;
    keep_picker_selection_visible(&mut picker, 4);
    assert_eq!(picker.scroll, 2);

    picker.selected = 4;
    keep_picker_selection_visible(&mut picker, 4);
    assert_eq!(picker.scroll, 2);
}
