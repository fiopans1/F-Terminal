use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;
use crate::git_status::GitStatus;
use crate::pty::Session;
use crate::shell::TerminalProfile;
use crate::term::{EventProxy, GridSize, Terminal};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitDirection {
    /// New pane on the left, side by side.
    Left,
    /// New pane on the right, side by side.
    Right,
    /// New pane above, stacked.
    Up,
    /// New pane below, stacked.
    Down,
}

#[derive(Clone, Debug)]
pub struct SplitNode {
    pub id: u64,
    pub direction: SplitDirection,
    pub ratio: f32,
    pub first: Box<LayoutNode>,
    pub second: Box<LayoutNode>,
}

#[derive(Clone, Debug)]
pub enum LayoutNode {
    Leaf(PaneId),
    Split(Box<SplitNode>),
}

/// Runtime-independent layout used to rebuild a saved tab. Leaves are indices
/// into the pane list instead of `PaneId`s, which only live for one process.
#[derive(Clone, Debug)]
pub enum LayoutSpec {
    Leaf(usize),
    Split {
        direction: SplitDirection,
        ratio: f32,
        first: Box<LayoutSpec>,
        second: Box<LayoutSpec>,
    },
}

fn build_layout(spec: &LayoutSpec, panes: &[PaneId], next_id: &mut u64) -> Option<LayoutNode> {
    match spec {
        LayoutSpec::Leaf(index) => panes.get(*index).copied().map(LayoutNode::Leaf),
        LayoutSpec::Split {
            direction,
            ratio,
            first,
            second,
        } => {
            let first = build_layout(first, panes, next_id)?;
            let second = build_layout(second, panes, next_id)?;
            let id = *next_id;
            *next_id += 1;
            Some(LayoutNode::Split(Box::new(SplitNode {
                id,
                direction: *direction,
                ratio: ratio.clamp(0.1, 0.9),
                first: Box::new(first),
                second: Box::new(second),
            })))
        }
    }
}

impl LayoutNode {
    pub fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split(split) => split.first.leaf_count() + split.second.leaf_count(),
        }
    }

    pub fn leaves(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Leaf(id) => out.push(*id),
            Self::Split(split) => {
                split.first.leaves(out);
                split.second.leaves(out);
            }
        }
    }

    pub fn first_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split(split) => split.first.first_leaf(),
        }
    }

    pub fn contains(&self, pane: PaneId) -> bool {
        match self {
            Self::Leaf(id) => *id == pane,
            Self::Split(split) => split.first.contains(pane) || split.second.contains(pane),
        }
    }

    /// Swap two leaves without changing the shape of the tree. Panes keep
    /// their PTYs, so this only changes the rectangle each terminal occupies.
    pub fn swap_leaves(&mut self, first: PaneId, second: PaneId) -> bool {
        if first == second || !self.contains(first) || !self.contains(second) {
            return false;
        }
        self.swap_leaves_inner(first, second);
        true
    }

    fn swap_leaves_inner(&mut self, first: PaneId, second: PaneId) {
        match self {
            Self::Leaf(id) if *id == first => *id = second,
            Self::Leaf(id) if *id == second => *id = first,
            Self::Split(split) => {
                split.first.swap_leaves_inner(first, second);
                split.second.swap_leaves_inner(first, second);
            }
            Self::Leaf(_) => {}
        }
    }

    /// Replace `target` with a split containing `target` and `new_pane`.
    pub fn split(
        &mut self,
        target: PaneId,
        new_pane: PaneId,
        direction: SplitDirection,
        split_id: u64,
    ) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                let old = Self::Leaf(target);
                let new = Self::Leaf(new_pane);
                // `first` is always the leading child (left/top) so the layout
                // engine only needs to know the split axis.
                let (first, second) = match direction {
                    SplitDirection::Left | SplitDirection::Up => (new, old),
                    SplitDirection::Right | SplitDirection::Down => (old, new),
                };
                *self = Self::Split(Box::new(SplitNode {
                    id: split_id,
                    direction,
                    ratio: 0.5,
                    first: Box::new(first),
                    second: Box::new(second),
                }));
                true
            }
            Self::Leaf(_) => false,
            Self::Split(split) => {
                split.first.split(target, new_pane, direction, split_id)
                    || split.second.split(target, new_pane, direction, split_id)
            }
        }
    }

    pub fn set_ratio(&mut self, split_id: u64, ratio: f32) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split(split) => {
                if split.id == split_id {
                    split.ratio = ratio.clamp(0.1, 0.9);
                    true
                } else {
                    split.first.set_ratio(split_id, ratio)
                        || split.second.set_ratio(split_id, ratio)
                }
            }
        }
    }

    /// Remove a leaf, collapsing its parent split.
    ///
    /// Returns the remaining tree (if any) and whether the target was found.
    pub fn remove(self, target: PaneId) -> (Option<Self>, bool) {
        match self {
            Self::Leaf(id) if id == target => (None, true),
            Self::Leaf(id) => (Some(Self::Leaf(id)), false),
            Self::Split(split) => {
                let SplitNode {
                    id,
                    direction,
                    ratio,
                    first,
                    second,
                } = *split;

                let (first, first_removed) = first.remove(target);
                let (second, second_removed) = second.remove(target);

                match (first, second) {
                    (Some(first), Some(second)) => (
                        Some(Self::Split(Box::new(SplitNode {
                            id,
                            direction,
                            ratio,
                            first: Box::new(first),
                            second: Box::new(second),
                        }))),
                        first_removed || second_removed,
                    ),
                    (Some(remaining), None) => (Some(remaining), true),
                    (None, Some(remaining)) => (Some(remaining), true),
                    (None, None) => (None, true),
                }
            }
        }
    }
}

/// Session fields needed when a pane is spawned after a restore.
#[derive(Clone, Copy)]
pub struct PaneRestore<'a> {
    pub session_key: u64,
    pub scrollback: Option<&'a Path>,
}

/// Startup cursor-inheritance handshake state for Windows ConPTY.
///
/// `portable-pty` opens ConPTY with `PSEUDOCONSOLE_INHERIT_CURSOR`, so ConPTY
/// immediately sends `\x1b[6n` and blocks waiting for `\x1b[<row>;<col>R`
/// within its initial dimensions. Calling `ResizePseudoConsole` or sending user
/// input before that handshake completes can deadlock ConPTY or drop the
/// inherited cursor position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupHandshake {
    Ready,
    AwaitingDsr,
    AwaitingAck,
}

impl StartupHandshake {
    /// Advance the startup handshake after processing one PTY chunk.
    /// Returns `true` when the handshake has just transitioned to `Ready`.
    pub(crate) fn advance(&mut self, bytes: &[u8], sent_pty_write: bool) -> bool {
        match *self {
            Self::Ready => false,
            Self::AwaitingDsr => {
                if sent_pty_write {
                    *self = Self::AwaitingAck;
                    false
                } else if !bytes.is_empty() && !b"\x1b[6n".starts_with(bytes) {
                    *self = Self::Ready;
                    true
                } else {
                    false
                }
            }
            Self::AwaitingAck => {
                *self = Self::Ready;
                true
            }
        }
    }
}

/// One PTY-backed terminal inside a tab.
pub struct Pane {
    pub id: PaneId,
    /// Stable key used by the session snapshot and its scrollback file.
    pub session_key: u64,
    pub terminal: Terminal,
    pub session: Session,
    pub grid: GridSize,
    /// Pending resize deferred while waiting for Windows ConPTY's initial
    /// cursor-inheritance handshake.
    deferred_resize: Option<GridSize>,
    startup_handshake: StartupHandshake,
    pub title: Option<String>,
    pub cwd: Option<PathBuf>,
    pub git_status: Option<GitStatus>,
    pub profile_id: String,
    /// Monotonic counter used to avoid re-exporting unchanged grids.
    pub content_revision: u64,
    /// Whether the PTY has produced output yet (used for the startup screen).
    pub has_output: bool,
    /// Completion is only considered after the user has edited the line.
    pub suggestion_armed: bool,
    /// Last time the PTY produced output, used by the agent fallback state.
    pub last_output: Instant,
    /// Revision of the `OSC 7501` records already consumed by the app.
    pub program_status_revision: u64,
    /// The shell reports its directory through `OSC 7`/`OSC 9;9`, which is
    /// more reliable than the process cwd on Windows PowerShell.
    pub cwd_from_shell: bool,
}

impl Pane {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: PaneId,
        grid: GridSize,
        proxy: EventLoopProxy<UserEvent>,
        profile: &TerminalProfile,
        cwd: PathBuf,
        restore: PaneRestore<'_>,
        scrollback_lines: usize,
        shell_integration: bool,
    ) -> Result<Self> {
        let grid = grid.clamped();
        // Start the shell before building the terminal or replaying history.
        // The reader is deferred until insertion, so the shell can run its rc
        // scripts while this worker prepares the terminal and scrollback.
        let session = Session::spawn(
            id,
            grid.lines,
            grid.cols,
            proxy.clone(),
            profile,
            &cwd,
            shell_integration,
        )
        .with_context(|| format!("failed to spawn shell for pane {}", id.0))?;
        let mut terminal = Terminal::new(grid, EventProxy::new(id, proxy), scrollback_lines);
        let mut restored = false;
        if let Some(path) = restore.scrollback
            && let Some(bytes) = crate::session::read_scrollback(path)
        {
            terminal.restore_scrollback(&bytes);
            restored = true;
        }

        Ok(Self {
            id,
            session_key: restore.session_key,
            terminal,
            session,
            grid,
            deferred_resize: None,
            startup_handshake: if cfg!(windows) {
                StartupHandshake::AwaitingDsr
            } else {
                StartupHandshake::Ready
            },
            title: None,
            cwd: Some(cwd),
            git_status: None,
            profile_id: profile.id.clone(),
            content_revision: u64::from(restored),
            has_output: restored,
            suggestion_armed: false,
            last_output: Instant::now(),
            program_status_revision: 0,
            cwd_from_shell: false,
        })
    }

    /// Begin forwarding PTY output once the pane is part of the workspace.
    pub fn start_reader(&mut self) -> bool {
        self.session.start_reader()
    }

    pub fn is_startup_handshake_ready(&self) -> bool {
        self.startup_handshake == StartupHandshake::Ready
    }

    /// Advance the startup ConPTY DSR/CPR handshake after processing a PTY
    /// output chunk. Returns `true` if a deferred resize was applied.
    pub fn advance_startup_handshake(&mut self, bytes: &[u8], sent_pty_write: bool) -> bool {
        if self.startup_handshake.advance(bytes, sent_pty_write) {
            self.finish_startup_handshake()
        } else {
            false
        }
    }

    /// Complete the startup handshake and flush any deferred resize.
    pub fn finish_startup_handshake(&mut self) -> bool {
        self.startup_handshake = StartupHandshake::Ready;
        if let Some(grid) = self.deferred_resize.take() {
            self.resize(grid)
        } else {
            false
        }
    }

    pub fn resize(&mut self, grid: GridSize) -> bool {
        if self.startup_handshake != StartupHandshake::Ready {
            self.deferred_resize = (grid != self.grid).then_some(grid);
            return false;
        }
        if grid == self.grid {
            return false;
        }
        self.terminal.resize(grid);
        self.session.resize(grid.lines, grid.cols);
        self.grid = grid;
        self.content_revision = self.content_revision.wrapping_add(1);
        true
    }

    pub fn apply_scrollback_limit(&mut self, lines: usize) {
        self.terminal.set_scrollback_limit(lines);
    }
}

/// A sidebar item: a tab that can contain one or more split panes.
pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub default_title: String,
    /// Title written by the user; it wins over the title reported by the pane.
    pub custom_title: Option<String>,
    /// Pinned tabs stay at the top of the sidebar.
    pub pinned: bool,
    pub layout: LayoutNode,
    pub focused: PaneId,
    /// Pane temporarily expanded to the whole terminal area.
    pub zoomed: Option<PaneId>,
    pub panes: HashMap<PaneId, Pane>,
}

impl Tab {
    pub fn leaves(&self) -> Vec<PaneId> {
        let mut leaves = Vec::new();
        self.layout.leaves(&mut leaves);
        leaves
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    PaneClosed,
    TabClosed,
    WorkspaceEmpty,
    NotFound,
}

pub struct Workspace {
    pub tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
}

impl Workspace {
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Add a new sidebar terminal with a single pane. The pane's PTY is
    /// created later by the layout pass, once its size is known.
    pub fn create_terminal(&mut self) -> (TabId, PaneId) {
        let tab_id = TabId(self.alloc_id());
        let pane_id = PaneId(self.alloc_id());

        self.tabs.push(Tab {
            id: tab_id,
            title: "New session".to_owned(),
            default_title: "New session".to_owned(),
            custom_title: None,
            pinned: false,
            layout: LayoutNode::Leaf(pane_id),
            focused: pane_id,
            zoomed: None,
            panes: HashMap::new(),
        });
        self.active = self.tabs.len() - 1;

        (tab_id, pane_id)
    }

    pub fn insert_pane(&mut self, pane: Pane) -> bool {
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.layout.contains(pane.id))
        {
            let focused = tab.focused == pane.id;
            tab.panes.insert(pane.id, pane);
            if focused {
                Self::refresh_title(tab);
            }
            true
        } else {
            false
        }
    }

    /// Rebuild a tab from a saved layout. Panes are created later by the
    /// layout pass, so `panes` only needs to be filled in order of the leaf
    /// indices in `layout`.
    pub fn restore_terminal(
        &mut self,
        layout: &LayoutSpec,
        pane_count: usize,
        focused: usize,
        title: Option<String>,
        pinned: bool,
        custom_title: Option<String>,
    ) -> Option<(TabId, Vec<PaneId>)> {
        if pane_count == 0 || focused >= pane_count {
            return None;
        }

        let panes: Vec<PaneId> = (0..pane_count).map(|_| PaneId(self.alloc_id())).collect();
        let mut next_split_id = self.next_id;
        let layout = build_layout(layout, &panes, &mut next_split_id)?;
        self.next_id = next_split_id;

        let mut leaves = Vec::new();
        layout.leaves(&mut leaves);
        if leaves.len() != pane_count {
            return None;
        }
        let unique: HashSet<PaneId> = leaves.iter().copied().collect();
        if unique.len() != pane_count {
            return None;
        }

        let tab_id = TabId(self.alloc_id());
        let default_title = title
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| "New session".to_owned());
        let custom_title = custom_title.filter(|title| !title.trim().is_empty());
        let title = custom_title
            .clone()
            .unwrap_or_else(|| default_title.clone());
        self.tabs.push(Tab {
            id: tab_id,
            title,
            default_title,
            custom_title,
            pinned,
            layout,
            focused: panes[focused],
            zoomed: None,
            panes: HashMap::new(),
        });
        self.active = self.tabs.len() - 1;

        Some((tab_id, panes))
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    /// Move a tab to a new position, keeping the currently active tab active.
    /// Pinned tabs always stay above unpinned ones.
    pub fn move_tab(&mut self, id: TabId, target: usize) -> bool {
        let Some(from) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        if self.tabs.len() < 2 {
            return false;
        }

        // `target` is an insertion index in the current list. Removing the tab
        // shifts everything after it one slot to the left.
        let mut target = self.clamp_tab_target(id, target);
        if from < target {
            target -= 1;
        }
        if from == target {
            return false;
        }

        let active = self.tabs.get(self.active).map(|tab| tab.id);
        let tab = self.tabs.remove(from);
        self.tabs.insert(target.min(self.tabs.len()), tab);

        if let Some(active) = active {
            self.active = self
                .tabs
                .iter()
                .position(|tab| tab.id == active)
                .unwrap_or(0);
        }
        true
    }

    /// Keep a drag target inside the pinned or unpinned group of `id`.
    pub fn clamp_tab_target(&self, id: TabId, target: usize) -> usize {
        let target = target.min(self.tabs.len());
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return target;
        };
        let pinned = self.tabs.iter().filter(|tab| tab.pinned).count();
        if tab.pinned {
            target.min(pinned)
        } else {
            target.max(pinned)
        }
    }

    /// Pin a tab at the top of the sidebar, or send it back to the unpinned
    /// group. The active tab keeps its selection after the reordering.
    pub fn set_pinned(&mut self, id: TabId, pinned: bool) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        if self.tabs[index].pinned == pinned {
            return false;
        }

        let active = self.tabs.get(self.active).map(|tab| tab.id);
        self.tabs[index].pinned = pinned;
        self.tabs.sort_by_key(|tab| !tab.pinned);

        if let Some(active) = active {
            self.active = self
                .tabs
                .iter()
                .position(|tab| tab.id == active)
                .unwrap_or(0);
        }
        true
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.tabs.iter().find_map(|tab| tab.panes.get(&id))
    }

    /// Whether a pane id is still referenced by any tab layout, even if its
    /// PTY has not been spawned yet.
    pub fn contains_pane(&self, id: PaneId) -> bool {
        self.tabs.iter().any(|tab| tab.layout.contains(id))
    }

    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.tabs.iter_mut().find_map(|tab| tab.panes.get_mut(&id))
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    pub fn active_tab_id(&self) -> Option<TabId> {
        self.tabs.get(self.active).map(|tab| tab.id)
    }

    pub fn focused_pane(&self) -> Option<PaneId> {
        self.active_tab().map(|tab| tab.focused)
    }

    pub fn is_pane_visible(&self, id: PaneId) -> bool {
        self.active_tab().is_some_and(|tab| match tab.zoomed {
            Some(zoomed) => zoomed == id,
            None => tab.layout.contains(id),
        })
    }

    pub fn select_tab(&mut self, id: TabId) -> bool {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
            self.active = index;
            true
        } else {
            false
        }
    }

    pub fn select_index(&mut self, index: usize) -> bool {
        if index < self.tabs.len() {
            self.active = index;
            true
        } else {
            false
        }
    }

    pub fn next_terminal(&mut self, delta: i32) -> bool {
        if self.tabs.is_empty() {
            return false;
        }
        let len = self.tabs.len() as i32;
        self.active = (self.active as i32 + delta).rem_euclid(len) as usize;
        true
    }

    /// Focus a pane, switching to its tab if necessary.
    pub fn focus_pane(&mut self, id: PaneId) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab.layout.contains(id)) else {
            return false;
        };

        self.active = index;
        let tab = &mut self.tabs[index];
        if !tab.layout.contains(id) {
            return false;
        }
        if tab.zoomed.is_some_and(|zoomed| zoomed != id) {
            tab.zoomed = None;
        }
        tab.focused = id;
        Self::refresh_title(tab);
        true
    }

    pub fn split_focused(&mut self, direction: SplitDirection) -> Option<PaneId> {
        let index = self.active;
        let target = self.tabs.get(index)?.focused;
        let new_pane = PaneId(self.alloc_id());
        let split_id = self.alloc_id();

        let tab = &mut self.tabs[index];
        if !tab.layout.split(target, new_pane, direction, split_id) {
            return None;
        }
        tab.focused = new_pane;
        tab.zoomed = None;
        Some(new_pane)
    }

    pub fn set_split_ratio(&mut self, split_id: u64, ratio: f32) -> bool {
        self.active_tab_mut()
            .is_some_and(|tab| tab.layout.set_ratio(split_id, ratio))
    }

    pub fn cycle_pane(&mut self, forward: bool) -> bool {
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let leaves = tab.leaves();
        if leaves.len() < 2 {
            return false;
        }
        let current = leaves.iter().position(|id| *id == tab.focused).unwrap_or(0);
        let next = if forward {
            (current + 1) % leaves.len()
        } else {
            (current + leaves.len() - 1) % leaves.len()
        };
        tab.focused = leaves[next];
        tab.zoomed = None;
        Self::refresh_title(tab);
        true
    }

    /// Interchange two panes inside the same tab. Their PTYs stay attached to
    /// each pane, so only the rectangle each terminal occupies changes.
    pub fn swap_panes(&mut self, first: PaneId, second: PaneId) -> bool {
        let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.layout.contains(first) && tab.layout.contains(second))
        else {
            return false;
        };
        if !tab.layout.swap_leaves(first, second) {
            return false;
        }
        tab.zoomed = None;
        Self::refresh_title(tab);
        true
    }

    /// Move a pane to one side of another pane in the same tab.
    pub fn move_pane_within_tab(
        &mut self,
        pane: PaneId,
        target: PaneId,
        direction: SplitDirection,
    ) -> bool {
        if pane == target {
            return false;
        }
        let split_id = self.alloc_id();
        let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.layout.contains(pane) && tab.layout.contains(target))
        else {
            return false;
        };

        let old = std::mem::replace(&mut tab.layout, LayoutNode::Leaf(PaneId(u64::MAX)));
        let (new_layout, removed) = old.remove(pane);
        let Some(mut layout) = new_layout else {
            // Both panes were in the same tree, so removing the only leaf is
            // impossible while a different target exists.
            tab.layout = LayoutNode::Leaf(pane);
            return false;
        };
        if !removed || !layout.contains(target) {
            tab.layout = layout;
            return false;
        }
        if !layout.split(target, pane, direction, split_id) {
            tab.layout = layout;
            return false;
        }
        tab.layout = layout;
        tab.focused = pane;
        tab.zoomed = None;
        Self::refresh_title(tab);
        true
    }

    /// Move a pane to another tab, splitting its focused pane.
    pub fn move_pane_to_tab(
        &mut self,
        pane: PaneId,
        target_tab: TabId,
        direction: SplitDirection,
    ) -> bool {
        let split_id = self.alloc_id();
        let Some(source_index) = self.tabs.iter().position(|tab| tab.layout.contains(pane)) else {
            return false;
        };
        let Some(target_index) = self.tabs.iter().position(|tab| tab.id == target_tab) else {
            return false;
        };
        if source_index == target_index {
            return false;
        }

        let old = std::mem::replace(
            &mut self.tabs[source_index].layout,
            LayoutNode::Leaf(PaneId(u64::MAX)),
        );
        let (new_layout, removed) = old.remove(pane);
        if !removed {
            if let Some(layout) = new_layout {
                self.tabs[source_index].layout = layout;
            }
            return false;
        }

        let pane_object = self.tabs[source_index].panes.remove(&pane);
        let source_empty = new_layout.is_none();
        if let Some(layout) = new_layout {
            let source = &mut self.tabs[source_index];
            source.layout = layout;
            if source.focused == pane {
                source.focused = source.layout.first_leaf();
            }
            if source.zoomed == Some(pane) || source.layout.leaf_count() == 1 {
                source.zoomed = None;
            }
            Self::refresh_title(source);
        }

        if source_empty {
            self.tabs.remove(source_index);
            if self.tabs.is_empty() {
                self.active = 0;
                return false;
            }
        }

        let Some(target_index) = self.tabs.iter().position(|tab| tab.id == target_tab) else {
            return false;
        };
        let target = &mut self.tabs[target_index];
        target.zoomed = None;
        if let Some(pane_object) = pane_object {
            target.panes.insert(pane, pane_object);
        }
        let anchor = if target.layout.contains(target.focused) {
            target.focused
        } else {
            target.layout.first_leaf()
        };
        let inserted = target.layout.split(anchor, pane, direction, split_id);
        debug_assert!(inserted, "target tab must contain a leaf to split");
        if !inserted {
            target.panes.remove(&pane);
            return false;
        }
        target.focused = pane;
        Self::refresh_title(target);
        self.active = target_index;
        true
    }

    /// Expand a pane over the whole terminal area, or restore the split.
    pub fn toggle_zoom(&mut self, pane: PaneId) -> Option<bool> {
        let tab = self.tabs.iter_mut().find(|tab| tab.layout.contains(pane))?;
        if tab.zoomed != Some(pane) && tab.layout.leaf_count() < 2 {
            return None;
        }
        if tab.zoomed == Some(pane) {
            tab.zoomed = None;
            Some(false)
        } else {
            tab.zoomed = Some(pane);
            tab.focused = pane;
            Self::refresh_title(tab);
            Some(true)
        }
    }

    pub fn set_pane_title(&mut self, id: PaneId, title: Option<String>) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.layout.contains(id)) else {
            return false;
        };

        if let Some(pane) = tab.panes.get_mut(&id) {
            pane.title = title;
        }

        if tab.focused == id {
            Self::refresh_title(tab);
        }
        true
    }

    /// Rename a tab. An empty title restores the automatic pane title.
    pub fn set_tab_custom_title(&mut self, id: TabId, title: Option<String>) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return false;
        };
        tab.custom_title = title
            .map(|title| title.trim().to_owned())
            .filter(|title| !title.is_empty());
        Self::refresh_title(tab);
        true
    }

    fn refresh_title(tab: &mut Tab) {
        if let Some(custom) = &tab.custom_title {
            tab.title = custom.clone();
            return;
        }
        tab.title = tab
            .panes
            .get(&tab.focused)
            .and_then(|pane| pane.title.clone())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| tab.default_title.clone());
    }

    pub fn close_pane(&mut self, id: PaneId) -> CloseOutcome {
        let Some(index) = self.tabs.iter().position(|tab| tab.layout.contains(id)) else {
            return CloseOutcome::NotFound;
        };

        let old = std::mem::replace(
            &mut self.tabs[index].layout,
            LayoutNode::Leaf(PaneId(u64::MAX)),
        );
        let (new_layout, removed) = old.remove(id);
        if !removed {
            if let Some(layout) = new_layout {
                self.tabs[index].layout = layout;
            }
            return CloseOutcome::NotFound;
        }

        self.tabs[index].panes.remove(&id);

        match new_layout {
            Some(layout) => {
                let tab = &mut self.tabs[index];
                tab.layout = layout;
                if tab.zoomed == Some(id) || tab.layout.leaf_count() == 1 {
                    tab.zoomed = None;
                }
                if tab.focused == id {
                    tab.focused = tab.layout.first_leaf();
                }
                Self::refresh_title(tab);
                CloseOutcome::PaneClosed
            }
            None => {
                self.tabs.remove(index);
                if self.tabs.is_empty() {
                    self.active = 0;
                    CloseOutcome::WorkspaceEmpty
                } else {
                    self.fix_active_after_removal(index);
                    CloseOutcome::TabClosed
                }
            }
        }
    }

    pub fn close_tab(&mut self, id: TabId) -> CloseOutcome {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return CloseOutcome::NotFound;
        };

        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.active = 0;
            return CloseOutcome::WorkspaceEmpty;
        }

        self.fix_active_after_removal(index);
        CloseOutcome::TabClosed
    }

    fn fix_active_after_removal(&mut self, removed_index: usize) {
        if removed_index < self.active {
            self.active -= 1;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
    }
}

#[cfg(test)]
#[path = "tests/workspace.rs"]
mod tests;
