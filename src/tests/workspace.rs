use super::*;

fn tree_two_panes() -> LayoutNode {
    LayoutNode::Split(Box::new(SplitNode {
        id: 10,
        direction: SplitDirection::Right,
        ratio: 0.5,
        first: Box::new(LayoutNode::Leaf(PaneId(1))),
        second: Box::new(LayoutNode::Leaf(PaneId(2))),
    }))
}

#[test]
fn restores_a_saved_split_layout() {
    let mut workspace = Workspace::new();
    let layout = LayoutSpec::Split {
        direction: SplitDirection::Right,
        ratio: 0.4,
        first: Box::new(LayoutSpec::Leaf(0)),
        second: Box::new(LayoutSpec::Split {
            direction: SplitDirection::Down,
            ratio: 0.6,
            first: Box::new(LayoutSpec::Leaf(1)),
            second: Box::new(LayoutSpec::Leaf(2)),
        }),
    };

    let (tab_id, panes) = workspace
        .restore_terminal(&layout, 3, 1, Some("saved".to_owned()), false, None)
        .unwrap();
    assert_eq!(workspace.tabs.len(), 1);
    assert_eq!(workspace.active_tab_id(), Some(tab_id));

    let tab = workspace.active_tab().unwrap();
    assert_eq!(tab.title, "saved");
    assert_eq!(tab.focused, panes[1]);
    assert_eq!(tab.leaves().len(), 3);
    assert!(tab.leaves().contains(&panes[2]));
}

#[test]
fn rejects_a_layout_with_repeated_leaves() {
    let mut workspace = Workspace::new();
    let layout = LayoutSpec::Split {
        direction: SplitDirection::Right,
        ratio: 0.5,
        first: Box::new(LayoutSpec::Leaf(0)),
        second: Box::new(LayoutSpec::Leaf(0)),
    };
    assert!(
        workspace
            .restore_terminal(&layout, 2, 0, None, false, None)
            .is_none()
    );
}

#[test]
fn reordering_tabs_keeps_the_active_tab() {
    let mut workspace = Workspace::new();
    let (first, _) = workspace.create_terminal();
    let (second, _) = workspace.create_terminal();
    let (third, _) = workspace.create_terminal();
    workspace.select_tab(second);
    assert_eq!(workspace.active_tab_id(), Some(second));

    assert!(workspace.move_tab(first, 3));
    let order: Vec<TabId> = workspace.tabs.iter().map(|tab| tab.id).collect();
    assert_eq!(order, vec![second, third, first]);
    assert_eq!(workspace.active_tab_id(), Some(second));

    assert!(workspace.move_tab(first, 0));
    let order: Vec<TabId> = workspace.tabs.iter().map(|tab| tab.id).collect();
    assert_eq!(order, vec![first, second, third]);
    assert_eq!(workspace.active_tab_id(), Some(second));

    assert!(!workspace.move_tab(second, 1));
}

#[test]
fn splitting_a_leaf_replaces_it() {
    let mut tree = LayoutNode::Leaf(PaneId(1));
    assert!(tree.split(PaneId(1), PaneId(2), SplitDirection::Down, 7));
    assert_eq!(tree.leaf_count(), 2);
    assert!(tree.contains(PaneId(1)));
    assert!(tree.contains(PaneId(2)));
}

#[test]
fn splitting_left_or_up_puts_the_new_pane_first() {
    for direction in [SplitDirection::Left, SplitDirection::Up] {
        let mut tree = LayoutNode::Leaf(PaneId(1));
        assert!(tree.split(PaneId(1), PaneId(2), direction, 7));
        match tree {
            LayoutNode::Split(split) => {
                assert_eq!(split.direction, direction);
                assert!(matches!(&*split.first, LayoutNode::Leaf(PaneId(2))));
                assert!(matches!(&*split.second, LayoutNode::Leaf(PaneId(1))));
            }
            _ => panic!("expected a split"),
        }
    }
}

#[test]
fn removing_a_pane_collapses_the_split() {
    let (remaining, removed) = tree_two_panes().remove(PaneId(2));
    assert!(removed);
    match remaining {
        Some(LayoutNode::Leaf(id)) => assert_eq!(id, PaneId(1)),
        _ => panic!("split should collapse to the surviving leaf"),
    }
}

#[test]
fn ratio_updates_by_split_id() {
    let mut tree = tree_two_panes();
    assert!(tree.set_ratio(10, 0.75));
    match tree {
        LayoutNode::Split(split) => assert_eq!(split.ratio, 0.75),
        _ => panic!("expected a split"),
    }
}

#[test]
fn tab_lifecycle_tracks_the_active_tab() {
    let mut workspace = Workspace::new();

    let (first_tab, first_pane) = workspace.create_terminal();
    let (second_tab, _second_pane) = workspace.create_terminal();
    assert_eq!(workspace.active_tab_id(), Some(second_tab));

    assert!(workspace.select_tab(first_tab));
    let split = workspace
        .split_focused(SplitDirection::Right)
        .expect("split should be created");
    assert_eq!(workspace.active_tab().unwrap().layout.leaf_count(), 2);
    assert_eq!(workspace.focused_pane(), Some(split));

    assert_eq!(workspace.close_pane(split), CloseOutcome::PaneClosed);
    assert_eq!(workspace.active_tab().unwrap().focused, first_pane);

    assert_eq!(workspace.close_pane(first_pane), CloseOutcome::TabClosed);
    assert_eq!(workspace.active_tab_id(), Some(second_tab));

    assert_eq!(
        workspace.close_tab(second_tab),
        CloseOutcome::WorkspaceEmpty
    );
    assert!(workspace.tabs.is_empty());
}

#[test]
fn closing_a_tab_closes_all_of_its_panes() {
    let mut workspace = Workspace::new();
    let (tab, _) = workspace.create_terminal();
    workspace
        .split_focused(SplitDirection::Right)
        .expect("first split");
    workspace
        .split_focused(SplitDirection::Down)
        .expect("second split");
    assert_eq!(workspace.active_tab().unwrap().layout.leaf_count(), 3);

    assert_eq!(workspace.close_tab(tab), CloseOutcome::WorkspaceEmpty);
    assert!(workspace.tabs.is_empty());
}

#[test]
fn closing_a_background_tab_keeps_the_active_one() {
    let mut workspace = Workspace::new();
    let (first, _) = workspace.create_terminal();
    let (second, _) = workspace.create_terminal();
    let (third, _) = workspace.create_terminal();
    assert_eq!(workspace.active_tab_id(), Some(third));

    assert!(workspace.select_tab(second));
    assert_eq!(workspace.close_tab(first), CloseOutcome::TabClosed);
    assert_eq!(workspace.active_tab_id(), Some(second));

    assert_eq!(workspace.close_tab(second), CloseOutcome::TabClosed);
    assert_eq!(workspace.active_tab_id(), Some(third));
}

#[test]
fn pinning_orders_tabs_and_keeps_the_active_one() {
    let mut workspace = Workspace::new();
    let (first, _) = workspace.create_terminal();
    let (second, _) = workspace.create_terminal();
    let (third, _) = workspace.create_terminal();
    workspace.select_tab(second);

    assert!(workspace.set_pinned(third, true));
    let order: Vec<TabId> = workspace.tabs.iter().map(|tab| tab.id).collect();
    assert_eq!(order, vec![third, first, second]);
    assert_eq!(workspace.active_tab_id(), Some(second));

    assert!(workspace.set_pinned(first, true));
    let order: Vec<TabId> = workspace.tabs.iter().map(|tab| tab.id).collect();
    assert_eq!(order, vec![third, first, second]);

    assert!(workspace.set_pinned(third, false));
    let order: Vec<TabId> = workspace.tabs.iter().map(|tab| tab.id).collect();
    assert_eq!(order, vec![first, third, second]);
}

#[test]
fn drag_targets_cannot_cross_the_pinned_boundary() {
    let mut workspace = Workspace::new();
    let (first, _) = workspace.create_terminal();
    let (second, _) = workspace.create_terminal();
    let (third, _) = workspace.create_terminal();
    workspace.set_pinned(first, true);
    workspace.set_pinned(second, true);

    assert_eq!(workspace.clamp_tab_target(third, 0), 2);
    assert_eq!(workspace.clamp_tab_target(first, 3), 2);
    assert!(!workspace.move_tab(third, 0));
    let order: Vec<TabId> = workspace.tabs.iter().map(|tab| tab.id).collect();
    assert_eq!(order, vec![first, second, third]);
}

#[test]
fn swapping_leaves_preserves_the_tree_shape() {
    let mut tree = LayoutNode::Split(Box::new(SplitNode {
        id: 10,
        direction: SplitDirection::Right,
        ratio: 0.4,
        first: Box::new(LayoutNode::Leaf(PaneId(1))),
        second: Box::new(LayoutNode::Split(Box::new(SplitNode {
            id: 11,
            direction: SplitDirection::Down,
            ratio: 0.6,
            first: Box::new(LayoutNode::Leaf(PaneId(2))),
            second: Box::new(LayoutNode::Leaf(PaneId(3))),
        }))),
    }));

    assert!(tree.swap_leaves(PaneId(1), PaneId(3)));
    let mut leaves = Vec::new();
    tree.leaves(&mut leaves);
    assert_eq!(leaves, vec![PaneId(3), PaneId(2), PaneId(1)]);

    let before = leaves.clone();
    assert!(!tree.swap_leaves(PaneId(1), PaneId(99)));
    leaves.clear();
    tree.leaves(&mut leaves);
    assert_eq!(leaves, before);
    assert!(!tree.swap_leaves(PaneId(1), PaneId(1)));
}

#[test]
fn swapping_panes_relocates_terminals_in_the_same_tab() {
    let mut workspace = Workspace::new();
    let (_tab, first) = workspace.create_terminal();
    let second = workspace.split_focused(SplitDirection::Right).unwrap();
    let third = workspace.split_focused(SplitDirection::Down).unwrap();

    let leaves = workspace.active_tab().unwrap().leaves();
    assert_eq!(leaves, vec![first, second, third]);
    assert!(workspace.swap_panes(first, third));
    assert_eq!(
        workspace.active_tab().unwrap().leaves(),
        vec![third, second, first]
    );
    assert_eq!(workspace.focused_pane(), Some(third));
}

#[test]
fn moving_a_pane_to_another_tab_keeps_both_layouts_valid() {
    let mut workspace = Workspace::new();
    let (first_tab, first) = workspace.create_terminal();
    let second = workspace.split_focused(SplitDirection::Right).unwrap();
    let (second_tab, third) = workspace.create_terminal();

    workspace.select_tab(first_tab);
    assert!(workspace.move_pane_to_tab(second, second_tab, SplitDirection::Right));
    assert_eq!(workspace.active_tab_id(), Some(second_tab));
    assert_eq!(workspace.focused_pane(), Some(second));
    assert_eq!(workspace.active_tab().unwrap().layout.leaf_count(), 2);
    assert_eq!(
        workspace.active_tab().unwrap().leaves(),
        vec![third, second]
    );
    assert_eq!(workspace.tabs.len(), 2);
    assert_eq!(workspace.tabs[0].leaves(), vec![first]);

    assert!(workspace.move_pane_to_tab(first, second_tab, SplitDirection::Down));
    assert_eq!(workspace.tabs.len(), 1);
    assert_eq!(workspace.active_tab_id(), Some(second_tab));
    assert_eq!(workspace.active_tab().unwrap().layout.leaf_count(), 3);
    assert!(workspace.active_tab().unwrap().layout.contains(first));
}

#[test]
fn moving_a_pane_to_one_side_keeps_focus_and_leaf_count() {
    let mut workspace = Workspace::new();
    let (_tab, first) = workspace.create_terminal();
    let _second = workspace.split_focused(SplitDirection::Right).unwrap();
    let third = workspace.split_focused(SplitDirection::Down).unwrap();

    assert!(workspace.move_pane_within_tab(third, first, SplitDirection::Left));
    let tab = workspace.active_tab().unwrap();
    assert_eq!(tab.layout.leaf_count(), 3);
    assert_eq!(tab.focused, third);
    assert!(!workspace.move_pane_within_tab(third, third, SplitDirection::Left));
}

#[test]
fn zooming_a_pane_survives_relayout_until_focus_or_split_changes() {
    let mut workspace = Workspace::new();
    let (_tab, first) = workspace.create_terminal();
    let second = workspace.split_focused(SplitDirection::Right).unwrap();

    assert_eq!(workspace.toggle_zoom(first), Some(true));
    assert_eq!(workspace.active_tab().unwrap().zoomed, Some(first));
    assert_eq!(workspace.focused_pane(), Some(first));
    assert_eq!(workspace.toggle_zoom(first), Some(false));

    assert_eq!(workspace.toggle_zoom(first), Some(true));
    assert!(workspace.focus_pane(second));
    assert_eq!(workspace.active_tab().unwrap().zoomed, None);

    assert_eq!(workspace.toggle_zoom(first), Some(true));
    assert!(workspace.split_focused(SplitDirection::Down).is_some());
    assert_eq!(workspace.active_tab().unwrap().zoomed, None);

    assert_eq!(workspace.toggle_zoom(first), Some(true));
    assert_eq!(workspace.close_pane(first), CloseOutcome::PaneClosed);
    assert_eq!(workspace.active_tab().unwrap().zoomed, None);
}

#[test]
fn a_single_pane_cannot_be_zoomed() {
    let mut workspace = Workspace::new();
    let (_tab, pane) = workspace.create_terminal();
    assert_eq!(workspace.toggle_zoom(pane), None);
    assert_eq!(workspace.active_tab().unwrap().zoomed, None);
}

#[test]
fn custom_titles_override_the_automatic_title() {
    let mut workspace = Workspace::new();
    let (tab, _) = workspace.create_terminal();

    assert!(workspace.set_tab_custom_title(tab, Some("  deploy  ".into())));
    assert_eq!(workspace.active_tab().unwrap().title, "deploy");
    assert_eq!(
        workspace.active_tab().unwrap().custom_title.as_deref(),
        Some("deploy")
    );

    assert!(workspace.set_tab_custom_title(tab, Some("   ".into())));
    assert_eq!(workspace.active_tab().unwrap().title, "New session");
    assert_eq!(workspace.active_tab().unwrap().custom_title, None);
}

#[test]
fn startup_handshake_waits_for_cpr_ack_and_unblocks_on_non_dsr_output() {
    let mut handshake = StartupHandshake::AwaitingDsr;
    assert!(!handshake.advance(b"\x1b[6n", true));
    assert_eq!(handshake, StartupHandshake::AwaitingAck);
    assert!(handshake.advance(b"\x1b[?9001h\x1b[?1004h", false));
    assert_eq!(handshake, StartupHandshake::Ready);
    assert!(!handshake.advance(b"prompt$ ", false));

    let mut plain = StartupHandshake::AwaitingDsr;
    assert!(plain.advance(b"prompt$ ", false));
    assert_eq!(plain, StartupHandshake::Ready);
}
