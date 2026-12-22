use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    pub const ALL: [Edge; 4] = [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right];

    pub fn as_str(self) -> &'static str {
        match self {
            Edge::Top => "top",
            Edge::Bottom => "bottom",
            Edge::Left => "left",
            Edge::Right => "right",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "top" => Some(Edge::Top),
            "bottom" => Some(Edge::Bottom),
            "left" => Some(Edge::Left),
            "right" => Some(Edge::Right),
            _ => None,
        }
    }

    pub fn is_horizontal_bar(self) -> bool {
        matches!(self, Edge::Top | Edge::Bottom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContainerSurface {
    Navigation,
    LsAll,
    Visits,
    Notifications,
    Empty,
}

impl ContainerSurface {
    pub fn as_str(self) -> &'static str {
        match self {
            ContainerSurface::Navigation => "navigation",
            ContainerSurface::LsAll => "ls-all",
            ContainerSurface::Visits => "visits",
            ContainerSurface::Notifications => "notifications",
            ContainerSurface::Empty => "empty",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "navigation" => Some(ContainerSurface::Navigation),
            "ls-all" => Some(ContainerSurface::LsAll),
            "visits" => Some(ContainerSurface::Visits),
            "notifications" => Some(ContainerSurface::Notifications),
            "empty" => Some(ContainerSurface::Empty),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrawerRow {
    Global,
    Content,
    Local,
}

impl DrawerRow {
    pub fn as_str(self) -> &'static str {
        match self {
            DrawerRow::Global => "global",
            DrawerRow::Content => "content",
            DrawerRow::Local => "local",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "global" => Some(DrawerRow::Global),
            "content" => Some(DrawerRow::Content),
            "local" => Some(DrawerRow::Local),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            DrawerRow::Global => DrawerRow::Content,
            DrawerRow::Content => DrawerRow::Local,
            DrawerRow::Local => DrawerRow::Global,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            DrawerRow::Global => DrawerRow::Local,
            DrawerRow::Content => DrawerRow::Global,
            DrawerRow::Local => DrawerRow::Content,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerPlacement {
    pub size: u16, // 1..=100 percentage
    pub shows: ContainerSurface,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerDefaults {
    pub top: ContainerPlacement,
    pub bottom: ContainerPlacement,
    pub left: ContainerPlacement,
    pub right: ContainerPlacement,
}

impl Default for ContainerDefaults {
    fn default() -> Self {
        Self {
            top: ContainerPlacement {
                size: 50,
                shows: ContainerSurface::Navigation,
            },
            bottom: ContainerPlacement {
                size: 35,
                shows: ContainerSurface::Visits,
            },
            left: ContainerPlacement {
                size: 35,
                shows: ContainerSurface::Notifications,
            },
            right: ContainerPlacement {
                size: 35,
                shows: ContainerSurface::LsAll,
            },
        }
    }
}

impl ContainerDefaults {
    pub fn get(&self, edge: Edge) -> &ContainerPlacement {
        match edge {
            Edge::Top => &self.top,
            Edge::Bottom => &self.bottom,
            Edge::Left => &self.left,
            Edge::Right => &self.right,
        }
    }

    pub fn get_mut(&mut self, edge: Edge) -> &mut ContainerPlacement {
        match edge {
            Edge::Top => &mut self.top,
            Edge::Bottom => &mut self.bottom,
            Edge::Left => &mut self.left,
            Edge::Right => &mut self.right,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrawerTerminalTab {
    pub name: String,
    pub terminal: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrawerTabList {
    pub active: usize, // 1-based when tabs non-empty, 0 when empty
    pub tabs: Vec<DrawerTerminalTab>,
}

impl DrawerTabList {
    pub fn clamp_active(&mut self) {
        if self.tabs.is_empty() {
            self.active = 0;
        } else if self.active == 0 || self.active > self.tabs.len() {
            self.active = self.tabs.len();
        }
    }

    pub fn active_tab(&self) -> Option<&DrawerTerminalTab> {
        if self.active == 0 || self.tabs.is_empty() {
            None
        } else {
            self.tabs.get(self.active - 1)
        }
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut DrawerTerminalTab> {
        if self.active == 0 || self.tabs.is_empty() {
            None
        } else {
            self.tabs.get_mut(self.active - 1)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContainerConfig {
    pub size: u16,
    pub shows: ContainerSurface,
    pub focused_row: DrawerRow,
    pub global_tabs: DrawerTabList,
    pub local_tabs: BTreeMap<u64, DrawerTabList>,
}

impl SessionContainerConfig {
    pub fn from_default(def: &ContainerPlacement) -> Self {
        Self {
            size: def.size.clamp(1, 100),
            shows: def.shows,
            focused_row: DrawerRow::Content,
            global_tabs: DrawerTabList::default(),
            local_tabs: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContainers {
    pub top: SessionContainerConfig,
    pub bottom: SessionContainerConfig,
    pub left: SessionContainerConfig,
    pub right: SessionContainerConfig,
}

impl Default for SessionContainers {
    fn default() -> Self {
        Self::from_defaults(&ContainerDefaults::default())
    }
}

impl SessionContainers {
    pub fn from_defaults(defs: &ContainerDefaults) -> Self {
        Self {
            top: SessionContainerConfig::from_default(&defs.top),
            bottom: SessionContainerConfig::from_default(&defs.bottom),
            left: SessionContainerConfig::from_default(&defs.left),
            right: SessionContainerConfig::from_default(&defs.right),
        }
    }

    pub fn get(&self, edge: Edge) -> &SessionContainerConfig {
        match edge {
            Edge::Top => &self.top,
            Edge::Bottom => &self.bottom,
            Edge::Left => &self.left,
            Edge::Right => &self.right,
        }
    }

    pub fn get_mut(&mut self, edge: Edge) -> &mut SessionContainerConfig {
        match edge {
            Edge::Top => &mut self.top,
            Edge::Bottom => &mut self.bottom,
            Edge::Left => &mut self.left,
            Edge::Right => &mut self.right,
        }
    }

    pub fn referenced_terminals(&self, out: &mut BTreeSet<String>) {
        for edge in Edge::ALL {
            let c = self.get(edge);
            for t in &c.global_tabs.tabs {
                out.insert(t.terminal.clone());
            }
            for list in c.local_tabs.values() {
                for t in &list.tabs {
                    out.insert(t.terminal.clone());
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActivityEvent {
    PaneCreated,
    PiSession,
    Vimcp,
    VimcpBlock,
    VimcpTerminal,
    Notice,
}

impl ActivityEvent {
    pub const ALL: [ActivityEvent; 6] = [
        ActivityEvent::PaneCreated,
        ActivityEvent::PiSession,
        ActivityEvent::Vimcp,
        ActivityEvent::VimcpBlock,
        ActivityEvent::VimcpTerminal,
        ActivityEvent::Notice,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ActivityEvent::PaneCreated => "pane-created",
            ActivityEvent::PiSession => "pi-session",
            ActivityEvent::Vimcp => "vimcp",
            ActivityEvent::VimcpBlock => "vimcp-block",
            ActivityEvent::VimcpTerminal => "vimcp-terminal",
            ActivityEvent::Notice => "notice",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pane-created" => Some(ActivityEvent::PaneCreated),
            "pi-session" => Some(ActivityEvent::PiSession),
            "vimcp" => Some(ActivityEvent::Vimcp),
            "vimcp-block" => Some(ActivityEvent::VimcpBlock),
            "vimcp-terminal" => Some(ActivityEvent::VimcpTerminal),
            "notice" => Some(ActivityEvent::Notice),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuiltinActivity {
    Welcome,
    Vimcp,
    Notification,
    GitStatus,
    PiLastSessionByPane,
}

impl BuiltinActivity {
    pub fn as_str(self) -> &'static str {
        match self {
            BuiltinActivity::Welcome => "welcome",
            BuiltinActivity::Vimcp => "vimcp",
            BuiltinActivity::Notification => "notification",
            BuiltinActivity::GitStatus => "git-status",
            BuiltinActivity::PiLastSessionByPane => "pi-last-session-by-pane",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "welcome" => Some(BuiltinActivity::Welcome),
            "vimcp" => Some(BuiltinActivity::Vimcp),
            "notification" => Some(BuiltinActivity::Notification),
            "git-status" => Some(BuiltinActivity::GitStatus),
            "pi-last-session-by-pane" => Some(BuiltinActivity::PiLastSessionByPane),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivityTarget {
    Builtin(BuiltinActivity),
    Script(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityRoute {
    pub name: String,
    pub target: ActivityTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogActivities {
    pub routes: BTreeMap<ActivityEvent, Vec<ActivityRoute>>,
}

impl Default for CatalogActivities {
    fn default() -> Self {
        let mut routes = BTreeMap::new();
        routes.insert(
            ActivityEvent::PaneCreated,
            vec![
                ActivityRoute {
                    name: "Welcome".to_string(),
                    target: ActivityTarget::Builtin(BuiltinActivity::Welcome),
                },
                ActivityRoute {
                    name: "GitStatus".to_string(),
                    target: ActivityTarget::Builtin(BuiltinActivity::GitStatus),
                },
            ],
        );
        routes.insert(
            ActivityEvent::PiSession,
            vec![
                ActivityRoute {
                    name: "Notification".to_string(),
                    target: ActivityTarget::Builtin(BuiltinActivity::Notification),
                },
                ActivityRoute {
                    name: "PiLastSessionByPane".to_string(),
                    target: ActivityTarget::Builtin(BuiltinActivity::PiLastSessionByPane),
                },
            ],
        );
        routes.insert(
            ActivityEvent::Vimcp,
            vec![ActivityRoute {
                name: "Vimcp".to_string(),
                target: ActivityTarget::Builtin(BuiltinActivity::Vimcp),
            }],
        );
        routes.insert(
            ActivityEvent::VimcpBlock,
            vec![ActivityRoute {
                name: "VimcpBlock".to_string(),
                target: ActivityTarget::Builtin(BuiltinActivity::Vimcp),
            }],
        );
        routes.insert(
            ActivityEvent::VimcpTerminal,
            vec![ActivityRoute {
                name: "VimcpTerminal".to_string(),
                target: ActivityTarget::Builtin(BuiltinActivity::Vimcp),
            }],
        );
        routes.insert(
            ActivityEvent::Notice,
            vec![ActivityRoute {
                name: "Notice".to_string(),
                target: ActivityTarget::Builtin(BuiltinActivity::Notification),
            }],
        );
        Self { routes }
    }
}

impl CatalogActivities {
    pub fn has_git_status_enabled(&self) -> bool {
        self.routes
            .get(&ActivityEvent::PaneCreated)
            .is_some_and(|list| {
                list.iter().any(|r| {
                    r.target == ActivityTarget::Builtin(BuiltinActivity::GitStatus)
                        || r.name == "GitStatus"
                })
            })
    }

    pub fn routes_for(&self, event: ActivityEvent) -> &[ActivityRoute] {
        self.routes.get(&event).map_or(&[], Vec::as_slice)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TerminalStatus {
    Running,
    Stopped,
    Exited,
}

impl TerminalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TerminalStatus::Running => "running",
            TerminalStatus::Stopped => "stopped",
            TerminalStatus::Exited => "exited",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "running" => Some(TerminalStatus::Running),
            "stopped" => Some(TerminalStatus::Stopped),
            "exited" => Some(TerminalStatus::Exited),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSpec {
    pub id: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub pid: Option<u32>,
    pub program: String,
    pub title: String,
    pub status: TerminalStatus,
}

impl TerminalSpec {
    pub fn new_shell(id: String, shell: &str, cwd: &str) -> Self {
        let prog = std::path::Path::new(shell)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("sh")
            .to_string();
        Self {
            id,
            command: shell.to_string(),
            args: Vec::new(),
            cwd: cwd.to_string(),
            pid: None,
            program: prog,
            title: String::new(),
            status: TerminalStatus::Running,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

impl SplitAxis {
    pub fn as_str(self) -> &'static str {
        match self {
            SplitAxis::Horizontal => "horizontal",
            SplitAxis::Vertical => "vertical",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "horizontal" => Some(SplitAxis::Horizontal),
            "vertical" => Some(SplitAxis::Vertical),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitNode {
    Leaf(u64),
    Split {
        axis: SplitAxis,
        share: u16, // 1..=999, default 500
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    pub fn contains_uid(&self, uid: u64) -> bool {
        match self {
            SplitNode::Leaf(u) => *u == uid,
            SplitNode::Split { first, second, .. } => {
                first.contains_uid(uid) || second.contains_uid(uid)
            }
        }
    }

    pub fn collect_leaves(&self, out: &mut Vec<u64>) {
        match self {
            SplitNode::Leaf(u) => out.push(*u),
            SplitNode::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    pub fn canonical_root_id(&self) -> u64 {
        let mut leaves = Vec::new();
        self.collect_leaves(&mut leaves);
        leaves.into_iter().min().unwrap_or(0)
    }

    pub fn replace_leaf_with_split(
        &mut self,
        target_uid: u64,
        axis: SplitAxis,
        new_uid: u64,
    ) -> bool {
        match self {
            SplitNode::Leaf(u) if *u == target_uid => {
                *self = SplitNode::Split {
                    axis,
                    share: 500,
                    first: Box::new(SplitNode::Leaf(target_uid)),
                    second: Box::new(SplitNode::Leaf(new_uid)),
                };
                true
            }
            SplitNode::Leaf(_) => false,
            SplitNode::Split { first, second, .. } => {
                first.replace_leaf_with_split(target_uid, axis, new_uid)
                    || second.replace_leaf_with_split(target_uid, axis, new_uid)
            }
        }
    }

    /// Removes `target_uid` from this split node, returning the remaining pruned node (or `None` if empty).
    pub fn remove_leaf(self, target_uid: u64) -> Option<SplitNode> {
        match self {
            SplitNode::Leaf(u) => {
                if u == target_uid {
                    None
                } else {
                    Some(SplitNode::Leaf(u))
                }
            }
            SplitNode::Split {
                axis,
                share,
                first,
                second,
            } => {
                let f = first.remove_leaf(target_uid);
                let s = second.remove_leaf(target_uid);
                match (f, s) {
                    (Some(f), Some(s)) => Some(SplitNode::Split {
                        axis,
                        share,
                        first: Box::new(f),
                        second: Box::new(s),
                    }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
        }
    }

    pub fn set_share_at_path(&mut self, path: &[bool], new_share: u16) -> bool {
        let clamped = new_share.clamp(1, 999);
        match (self, path.split_first()) {
            (SplitNode::Split { share, .. }, None) => {
                *share = clamped;
                true
            }
            (SplitNode::Split { first, second, .. }, Some((&go_second, rest))) => {
                if go_second {
                    second.set_share_at_path(rest, clamped)
                } else {
                    first.set_share_at_path(rest, clamped)
                }
            }
            _ => false,
        }
    }

    pub fn validate(&self, valid_panes: &BTreeSet<u64>, seen: &mut BTreeSet<u64>) -> Result<(), String> {
        match self {
            SplitNode::Leaf(uid) => {
                if !valid_panes.contains(uid) {
                    return Err(format!("split leaf references missing pane uid {uid}"));
                }
                if !seen.insert(*uid) {
                    return Err(format!("split leaf duplicates pane uid {uid}"));
                }
                Ok(())
            }
            SplitNode::Split {
                share,
                first,
                second,
                ..
            } => {
                if !(1..=999).contains(share) {
                    return Err(format!("split share {share} out of valid range 1..=999"));
                }
                first.validate(valid_panes, seen)?;
                second.validate(valid_panes, seen)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneState {
    pub uid: u64,
    pub name: String,
    pub terminal: String,
    pub pi_session: Option<String>,
    pub pi_command: Option<String>,
}

/// One window layout slot: either a standalone pane or one entire binary split tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowFrame {
    Standalone(u64),
    Split { split_index: usize, tree: SplitNode },
}

impl WindowFrame {
    pub fn contains_pane(&self, uid: u64) -> bool {
        match self {
            WindowFrame::Standalone(u) => *u == uid,
            WindowFrame::Split { tree, .. } => tree.contains_uid(uid),
        }
    }

    pub fn frame_token(&self) -> u64 {
        match self {
            WindowFrame::Standalone(u) => *u,
            WindowFrame::Split { tree, .. } => tree.canonical_root_id(),
        }
    }

    pub fn primary_pane_uid(&self, active_pane_uid: Option<u64>) -> u64 {
        if let Some(a) = active_pane_uid {
            if self.contains_pane(a) {
                return a;
            }
        }
        match self {
            WindowFrame::Standalone(u) => *u,
            WindowFrame::Split { tree, .. } => {
                let mut leaves = Vec::new();
                tree.collect_leaves(&mut leaves);
                leaves.first().copied().unwrap_or(0)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    pub name: String,
    pub layout: String,
    pub active: usize, // 1-based pane index
    pub panes: Vec<PaneState>,
    pub splits: Vec<SplitNode>,
}

impl WindowState {
    pub fn clamp_active(&mut self) {
        if self.panes.is_empty() {
            self.active = 1;
        } else if self.active == 0 || self.active > self.panes.len() {
            self.active = self.panes.len();
        }
    }

    pub fn active_pane(&self) -> Option<&PaneState> {
        self.panes.get(self.active.saturating_sub(1))
    }

    pub fn active_pane_mut(&mut self) -> Option<&mut PaneState> {
        self.panes.get_mut(self.active.saturating_sub(1))
    }

    pub fn pane_by_uid(&self, uid: u64) -> Option<&PaneState> {
        self.panes.iter().find(|p| p.uid == uid)
    }

    pub fn pane_by_uid_mut(&mut self, uid: u64) -> Option<&mut PaneState> {
        self.panes.iter_mut().find(|p| p.uid == uid)
    }

    pub fn focus_pane_uid(&mut self, uid: u64) -> bool {
        if let Some(pos) = self.panes.iter().position(|p| p.uid == uid) {
            self.active = pos + 1;
            true
        } else {
            false
        }
    }

    pub fn frames(&self) -> Vec<WindowFrame> {
        let mut emitted_splits = BTreeSet::new();
        let mut out = Vec::new();
        for pane in &self.panes {
            if let Some((idx, split)) = self
                .splits
                .iter()
                .enumerate()
                .find(|(_, s)| s.contains_uid(pane.uid))
            {
                if emitted_splits.insert(idx) {
                    out.push(WindowFrame::Split {
                        split_index: idx,
                        tree: split.clone(),
                    });
                }
            } else {
                out.push(WindowFrame::Standalone(pane.uid));
            }
        }
        out
    }

    pub fn active_frame(&self) -> Option<WindowFrame> {
        let active_uid = self.active_pane()?.uid;
        self.frames()
            .into_iter()
            .find(|f| f.contains_pane(active_uid))
    }

    pub fn split_pane(&mut self, target_uid: u64, axis: SplitAxis, new_pane: PaneState) -> bool {
        if self.pane_by_uid(target_uid).is_none() {
            return false;
        }
        let new_uid = new_pane.uid;
        let insert_pos = self
            .panes
            .iter()
            .position(|p| p.uid == target_uid)
            .map_or(self.panes.len(), |i| i + 1);
        self.panes.insert(insert_pos, new_pane);

        let mut replaced = false;
        for split in &mut self.splits {
            if split.replace_leaf_with_split(target_uid, axis, new_uid) {
                replaced = true;
                break;
            }
        }
        if !replaced {
            self.splits.push(SplitNode::Split {
                axis,
                share: 500,
                first: Box::new(SplitNode::Leaf(target_uid)),
                second: Box::new(SplitNode::Leaf(new_uid)),
            });
        }
        self.focus_pane_uid(new_uid);
        true
    }

    /// Detaches a pane out of its split tree into a standalone frame in this window.
    pub fn detach_pane_from_split(&mut self, uid: u64) -> bool {
        let mut changed = false;
        let old_splits = std::mem::take(&mut self.splits);
        for split in old_splits {
            if split.contains_uid(uid) {
                changed = true;
                if let Some(rem) = split.remove_leaf(uid) {
                    if matches!(rem, SplitNode::Split { .. }) {
                        self.splits.push(rem);
                    }
                }
            } else {
                self.splits.push(split);
            }
        }
        changed
    }

    pub fn remove_pane_uid(&mut self, uid: u64) -> bool {
        let Some(pos) = self.panes.iter().position(|p| p.uid == uid) else {
            return false;
        };
        self.panes.remove(pos);
        let _ = self.detach_pane_from_split(uid);
        self.clamp_active();
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub name: String,
    pub layout: String,
    pub active: usize, // 1-based window index
    pub windows: Vec<WindowState>,
}

impl WorkspaceState {
    pub fn clamp_active(&mut self) {
        if self.windows.is_empty() {
            self.active = 1;
        } else if self.active == 0 || self.active > self.windows.len() {
            self.active = self.windows.len();
        }
        for win in &mut self.windows {
            win.clamp_active();
        }
    }

    pub fn active_window(&self) -> Option<&WindowState> {
        self.windows.get(self.active.saturating_sub(1))
    }

    pub fn active_window_mut(&mut self) -> Option<&mut WindowState> {
        self.windows.get_mut(self.active.saturating_sub(1))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionState {
    pub id: String,
    pub name: String,
    pub sequence: u64,
    pub active: usize, // 1-based workspace index
    pub containers: SessionContainers,
    pub terminals: Vec<TerminalSpec>,
    pub workspaces: Vec<WorkspaceState>,
}

impl SessionState {
    pub fn new_default(
        id: &str,
        name: &str,
        shell: &str,
        cwd: &str,
        container_defaults: &ContainerDefaults,
    ) -> Self {
        let term = TerminalSpec::new_shell("1".to_string(), shell, cwd);
        let pane = PaneState {
            uid: 1,
            name: "pane-1".to_string(),
            terminal: "1".to_string(),
            pi_session: None,
            pi_command: None,
        };
        let win = WindowState {
            name: "window-1".to_string(),
            layout: "tabs".to_string(),
            active: 1,
            panes: vec![pane],
            splits: Vec::new(),
        };
        let ws = WorkspaceState {
            name: "workspace-1".to_string(),
            layout: "tabs".to_string(),
            active: 1,
            windows: vec![win],
        };
        Self {
            id: id.to_string(),
            name: name.to_string(),
            sequence: 1,
            active: 1,
            containers: SessionContainers::from_defaults(container_defaults),
            terminals: vec![term],
            workspaces: vec![ws],
        }
    }

    pub fn alloc_uid(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    pub fn alloc_terminal_id(&mut self) -> String {
        let mut candidate = self.sequence.max(self.terminals.len() as u64) + 1;
        while self
            .terminals
            .iter()
            .any(|t| t.id == candidate.to_string())
        {
            candidate += 1;
        }
        if candidate > self.sequence {
            self.sequence = candidate;
        }
        candidate.to_string()
    }

    pub fn clamp_active(&mut self) {
        if self.workspaces.is_empty() {
            self.active = 1;
        } else if self.active == 0 || self.active > self.workspaces.len() {
            self.active = self.workspaces.len();
        }
        for ws in &mut self.workspaces {
            ws.clamp_active();
        }
    }

    pub fn active_workspace(&self) -> Option<&WorkspaceState> {
        self.workspaces.get(self.active.saturating_sub(1))
    }

    pub fn active_workspace_mut(&mut self) -> Option<&mut WorkspaceState> {
        self.workspaces.get_mut(self.active.saturating_sub(1))
    }

    pub fn active_pane(&self) -> Option<&PaneState> {
        self.active_workspace()?.active_window()?.active_pane()
    }

    pub fn active_pane_mut(&mut self) -> Option<&mut PaneState> {
        self.active_workspace_mut()?
            .active_window_mut()?
            .active_pane_mut()
    }

    pub fn terminal_by_id(&self, id: &str) -> Option<&TerminalSpec> {
        self.terminals.iter().find(|t| t.id == id)
    }

    pub fn terminal_by_id_mut(&mut self, id: &str) -> Option<&mut TerminalSpec> {
        self.terminals.iter_mut().find(|t| t.id == id)
    }

    pub fn find_pane_location(&self, uid: u64) -> Option<(usize, usize, usize)> {
        for (ws_i, ws) in self.workspaces.iter().enumerate() {
            for (win_i, win) in ws.windows.iter().enumerate() {
                for (p_i, pane) in win.panes.iter().enumerate() {
                    if pane.uid == uid {
                        return Some((ws_i + 1, win_i + 1, p_i + 1));
                    }
                }
            }
        }
        None
    }

    pub fn focus_pane_uid(&mut self, uid: u64) -> bool {
        if let Some((ws_1, win_1, p_1)) = self.find_pane_location(uid) {
            self.active = ws_1;
            self.workspaces[ws_1 - 1].active = win_1;
            self.workspaces[ws_1 - 1].windows[win_1 - 1].active = p_1;
            true
        } else {
            false
        }
    }

    /// Merges `source_uid` into `target_uid`'s split within this session (`m` in native navigation).
    pub fn merge_pane_into_split(
        &mut self,
        source_uid: u64,
        target_uid: u64,
        axis: SplitAxis,
    ) -> bool {
        if source_uid == target_uid {
            return false;
        }
        let Some((src_ws, src_win, _)) = self.find_pane_location(source_uid) else {
            return false;
        };
        let Some((dst_ws, dst_win, _)) = self.find_pane_location(target_uid) else {
            return false;
        };

        if src_ws == dst_ws && src_win == dst_win {
            let win = &mut self.workspaces[dst_ws - 1].windows[dst_win - 1];
            let _ = win.detach_pane_from_split(source_uid);
            let mut attached = false;
            for split in &mut win.splits {
                if split.replace_leaf_with_split(target_uid, axis, source_uid) {
                    attached = true;
                    break;
                }
            }
            if !attached {
                win.splits.push(SplitNode::Split {
                    axis,
                    share: 500,
                    first: Box::new(SplitNode::Leaf(target_uid)),
                    second: Box::new(SplitNode::Leaf(source_uid)),
                });
            }
            win.focus_pane_uid(source_uid);
            return true;
        }

        // Cross-window merge within the same session: move pane placement and cascade empty groups.
        let src_pane = self.workspaces[src_ws - 1].windows[src_win - 1]
            .pane_by_uid(source_uid)
            .cloned();
        let Some(pane_copy) = src_pane else {
            return false;
        };
        self.workspaces[src_ws - 1].windows[src_win - 1].remove_pane_uid(source_uid);

        let dst_window = &mut self.workspaces[dst_ws - 1].windows[dst_win - 1];
        let _ = dst_window.split_pane(target_uid, axis, pane_copy);
        self.cascade_empty_groups();
        let _ = self.focus_pane_uid(source_uid);
        true
    }

    /// Removes empty windows and empty workspaces; returns `true` if the session still has >=1 workspace.
    pub fn cascade_empty_groups(&mut self) -> bool {
        let mut live_pane_uids = BTreeSet::new();
        for ws in &mut self.workspaces {
            ws.windows.retain(|win| !win.panes.is_empty());
            for win in &ws.windows {
                for p in &win.panes {
                    live_pane_uids.insert(p.uid);
                }
            }
        }
        self.workspaces.retain(|ws| !ws.windows.is_empty());
        for edge in Edge::ALL {
            self.containers
                .get_mut(edge)
                .local_tabs
                .retain(|uid, _| live_pane_uids.contains(uid));
        }
        self.clamp_active();
        !self.workspaces.is_empty()
    }

    /// Drops terminals not referenced by any pane or drawer tab, returning dropped terminal IDs.
    pub fn drop_unreferenced_terminals(&mut self) -> Vec<String> {
        let mut referenced = BTreeSet::new();
        for ws in &self.workspaces {
            for win in &ws.windows {
                for pane in &win.panes {
                    referenced.insert(pane.terminal.clone());
                }
            }
        }
        self.containers.referenced_terminals(&mut referenced);
        let mut dropped = Vec::new();
        self.terminals.retain(|t| {
            if referenced.contains(&t.id) {
                true
            } else {
                dropped.push(t.id.clone());
                false
            }
        });
        dropped
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("session id must not be empty".to_string());
        }
        if self.workspaces.is_empty() {
            return Err(format!("session '{}' must have at least one workspace", self.id));
        }
        if self.active == 0 || self.active > self.workspaces.len() {
            return Err(format!(
                "session '{}' active workspace index {} out of 1..={}",
                self.id,
                self.active,
                self.workspaces.len()
            ));
        }
        let term_ids: BTreeSet<&str> = self.terminals.iter().map(|t| t.id.as_str()).collect();
        if term_ids.len() != self.terminals.len() {
            return Err(format!("session '{}' contains duplicate terminal ids", self.id));
        }
        let mut all_uids = BTreeSet::new();
        for (ws_idx, ws) in self.workspaces.iter().enumerate() {
            if ws.windows.is_empty() {
                return Err(format!(
                    "session '{}' workspace {} must have at least one window",
                    self.id,
                    ws_idx + 1
                ));
            }
            if ws.active == 0 || ws.active > ws.windows.len() {
                return Err(format!(
                    "session '{}' workspace {} active window index {} out of 1..={}",
                    self.id,
                    ws_idx + 1,
                    ws.active,
                    ws.windows.len()
                ));
            }
            for (win_idx, win) in ws.windows.iter().enumerate() {
                if win.panes.is_empty() {
                    return Err(format!(
                        "session '{}' workspace {} window {} must have at least one pane",
                        self.id,
                        ws_idx + 1,
                        win_idx + 1
                    ));
                }
                if win.active == 0 || win.active > win.panes.len() {
                    return Err(format!(
                        "session '{}' workspace {} window {} active pane index {} out of 1..={}",
                        self.id,
                        ws_idx + 1,
                        win_idx + 1,
                        win.active,
                        win.panes.len()
                    ));
                }
                let mut win_uids = BTreeSet::new();
                for pane in &win.panes {
                    if !term_ids.contains(pane.terminal.as_str()) {
                        return Err(format!(
                            "pane uid {} references unknown terminal '{}'",
                            pane.uid, pane.terminal
                        ));
                    }
                    if !all_uids.insert(pane.uid) {
                        return Err(format!("duplicate pane uid {} in session '{}'", pane.uid, self.id));
                    }
                    win_uids.insert(pane.uid);
                }
                let mut seen_leaves = BTreeSet::new();
                for split in &win.splits {
                    if matches!(split, SplitNode::Leaf(_)) {
                        return Err("top-level split tree must be a binary split, not a bare leaf".to_string());
                    }
                    split.validate(&win_uids, &mut seen_leaves)?;
                }
            }
        }
        for edge in Edge::ALL {
            let c = self.containers.get(edge);
            if !(1..=100).contains(&c.size) {
                return Err(format!(
                    "container '{}' size {} out of 1..=100",
                    edge.as_str(),
                    c.size
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClientMode {
    Insert,
    Normal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NavRepr {
    Native,
    Fs,
    LsAll,
}

impl NavRepr {
    pub fn as_str(self) -> &'static str {
        match self {
            NavRepr::Native => "native",
            NavRepr::Fs => "fs",
            NavRepr::LsAll => "ls-all",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "native" => Some(NavRepr::Native),
            "fs" => Some(NavRepr::Fs),
            "ls-all" => Some(NavRepr::LsAll),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            NavRepr::Native => NavRepr::Fs,
            NavRepr::Fs => NavRepr::LsAll,
            NavRepr::LsAll => NavRepr::Native,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            NavRepr::Native => NavRepr::LsAll,
            NavRepr::Fs => NavRepr::Native,
            NavRepr::LsAll => NavRepr::Fs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HierarchyLevel {
    Session,
    Workspace,
    Window,
    Pane,
}

impl HierarchyLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            HierarchyLevel::Session => "session",
            HierarchyLevel::Workspace => "workspace",
            HierarchyLevel::Window => "window",
            HierarchyLevel::Pane => "pane",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "session" => Some(HierarchyLevel::Session),
            "workspace" => Some(HierarchyLevel::Workspace),
            "window" => Some(HierarchyLevel::Window),
            "pane" => Some(HierarchyLevel::Pane),
            _ => None,
        }
    }

    pub fn left(self) -> Self {
        match self {
            HierarchyLevel::Session => HierarchyLevel::Session,
            HierarchyLevel::Workspace => HierarchyLevel::Session,
            HierarchyLevel::Window => HierarchyLevel::Workspace,
            HierarchyLevel::Pane => HierarchyLevel::Window,
        }
    }

    pub fn right(self) -> Self {
        match self {
            HierarchyLevel::Session => HierarchyLevel::Workspace,
            HierarchyLevel::Workspace => HierarchyLevel::Window,
            HierarchyLevel::Window => HierarchyLevel::Pane,
            HierarchyLevel::Pane => HierarchyLevel::Pane,
        }
    }
}

/// 1-based cursor path inside `native` navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyCursor {
    pub column: HierarchyLevel,
    pub session: usize,
    pub workspace: usize,
    pub window: usize,
    pub pane: usize,
    pub fs_index: usize,
    pub ls_index: usize,
}

impl Default for HierarchyCursor {
    fn default() -> Self {
        Self {
            column: HierarchyLevel::Pane,
            session: 1,
            workspace: 1,
            window: 1,
            pane: 1,
            fs_index: 0,
            ls_index: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StableTarget {
    pub session_id: String,
    pub pane_uid: u64,
    pub terminal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavTab {
    pub title: String,
    pub repr: NavRepr,
    pub cursor: HierarchyCursor,
    pub marks: Vec<usize>, // 1-based marked sibling indices at current column
    pub query: String,
    pub query_typing: bool,
    pub query_frozen: bool,
    pub search_cursor: usize,
    pub frozen_targets: Vec<StableTarget>,
    pub merge_source_uid: Option<u64>,
}

impl Default for NavTab {
    fn default() -> Self {
        Self {
            title: "nav-1".to_string(),
            repr: NavRepr::Native,
            cursor: HierarchyCursor::default(),
            marks: Vec::new(),
            query: String::new(),
            query_typing: false,
            query_frozen: false,
            search_cursor: 0,
            frozen_targets: Vec::new(),
            merge_source_uid: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LsAllItemMode {
    Pane,
    Frame,
}

impl LsAllItemMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LsAllItemMode::Pane => "pane",
            LsAllItemMode::Frame => "frame",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pane" => Some(LsAllItemMode::Pane),
            "frame" => Some(LsAllItemMode::Frame),
            _ => None,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            LsAllItemMode::Pane => LsAllItemMode::Frame,
            LsAllItemMode::Frame => LsAllItemMode::Pane,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LsAllSortTab {
    Fs,
    WorkspaceWindow,
}

impl LsAllSortTab {
    pub fn as_str(self) -> &'static str {
        match self {
            LsAllSortTab::Fs => "fs",
            LsAllSortTab::WorkspaceWindow => "workspace-window",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fs" => Some(LsAllSortTab::Fs),
            "workspace-window" | "workspace+window" => Some(LsAllSortTab::WorkspaceWindow),
            _ => None,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            LsAllSortTab::Fs => LsAllSortTab::WorkspaceWindow,
            LsAllSortTab::WorkspaceWindow => LsAllSortTab::Fs,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LsAllState {
    pub mode: LsAllItemMode,
    pub ascending: bool,
    pub sort_tab: LsAllSortTab,
    pub cursor: usize,
}

impl Default for LsAllState {
    fn default() -> Self {
        Self {
            mode: LsAllItemMode::Pane,
            ascending: true,
            sort_tab: LsAllSortTab::Fs,
            cursor: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VisitsTab {
    LastVisited,
    MostVisited,
    LongVisited,
}

impl VisitsTab {
    pub fn as_str(self) -> &'static str {
        match self {
            VisitsTab::LastVisited => "last-visited",
            VisitsTab::MostVisited => "most-visited",
            VisitsTab::LongVisited => "long-visited",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "last-visited" => Some(VisitsTab::LastVisited),
            "most-visited" => Some(VisitsTab::MostVisited),
            "long-visited" => Some(VisitsTab::LongVisited),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            VisitsTab::LastVisited => VisitsTab::MostVisited,
            VisitsTab::MostVisited => VisitsTab::LongVisited,
            VisitsTab::LongVisited => VisitsTab::LastVisited,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            VisitsTab::LastVisited => VisitsTab::LongVisited,
            VisitsTab::MostVisited => VisitsTab::LastVisited,
            VisitsTab::LongVisited => VisitsTab::MostVisited,
        }
    }
}

/// Identifies one frame (window layout slot) across sessions so focus switches
/// inside the same binary split tree do NOT record a new visit.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameIdentity {
    pub session_id: String,
    pub frame_token: u64,
    pub representative_pane_uid: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitRecord {
    pub session_id: String,
    pub frame_token: u64,
    pub pane_uid: u64,
    pub label: String,
    pub visit_count: u64,
    pub dwell_ms: u64,
    pub last_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitsState {
    pub tab: VisitsTab,
    pub cursor: usize,
    pub seq: u64,
    pub entries: Vec<VisitRecord>, // ordered by `last-visited` (manually reorderable with J/K), max 20
    pub current_frame: Option<(String, u64)>,
}

impl Default for VisitsState {
    fn default() -> Self {
        Self {
            tab: VisitsTab::LastVisited,
            cursor: 0,
            seq: 0,
            entries: Vec::new(),
            current_frame: None,
        }
    }
}

impl VisitsState {
    pub const MAX_ENTRIES: usize = 20;

    /// Records a frame transition. If `(session_id, frame_token)` equals `current_frame`
    /// (focus switch inside the same split frame), does NOT record a new visit.
    pub fn on_focus_frame(
        &mut self,
        session_id: &str,
        frame_token: u64,
        pane_uid: u64,
        label: String,
    ) {
        if self
            .current_frame
            .as_ref()
            .is_some_and(|(s, tok)| s == session_id && *tok == frame_token)
        {
            if let Some(existing) = self
                .entries
                .iter_mut()
                .find(|e| e.session_id == session_id && e.frame_token == frame_token)
            {
                existing.pane_uid = pane_uid;
                existing.label = label;
            }
            return;
        }

        self.current_frame = Some((session_id.to_string(), frame_token));
        self.seq += 1;
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.session_id == session_id && e.frame_token == frame_token)
        {
            let mut rec = self.entries.remove(pos);
            rec.pane_uid = pane_uid;
            rec.label = label;
            rec.visit_count += 1;
            rec.last_seq = self.seq;
            self.entries.insert(0, rec);
        } else {
            self.entries.insert(
                0,
                VisitRecord {
                    session_id: session_id.to_string(),
                    frame_token,
                    pane_uid,
                    label,
                    visit_count: 1,
                    dwell_ms: 0,
                    last_seq: self.seq,
                },
            );
            if self.entries.len() > Self::MAX_ENTRIES {
                self.entries.truncate(Self::MAX_ENTRIES);
            }
        }
    }

    pub fn add_dwell(&mut self, delta_ms: u64) {
        let Some((ref sid, tok)) = self.current_frame else {
            return;
        };
        if let Some(rec) = self
            .entries
            .iter_mut()
            .find(|e| &e.session_id == sid && e.frame_token == tok)
        {
            rec.dwell_ms = rec.dwell_ms.saturating_add(delta_ms);
        }
    }

    pub fn move_last_visited(&mut self, down: bool) {
        if self.tab != VisitsTab::LastVisited || self.entries.len() < 2 {
            return;
        }
        let idx = self.cursor.min(self.entries.len() - 1);
        if down && idx + 1 < self.entries.len() {
            self.entries.swap(idx, idx + 1);
            self.cursor = idx + 1;
        } else if !down && idx > 0 {
            self.entries.swap(idx, idx - 1);
            self.cursor = idx - 1;
        }
    }

    pub fn ordered_for_active_tab(&self) -> Vec<VisitRecord> {
        let mut out = self.entries.clone();
        match self.tab {
            VisitsTab::LastVisited => {}
            VisitsTab::MostVisited => {
                out.sort_by(|a, b| {
                    b.visit_count
                        .cmp(&a.visit_count)
                        .then_with(|| b.last_seq.cmp(&a.last_seq))
                });
            }
            VisitsTab::LongVisited => {
                out.sort_by(|a, b| {
                    b.dwell_ms
                        .cmp(&a.dwell_ms)
                        .then_with(|| b.visit_count.cmp(&a.visit_count))
                });
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShelfMode {
    Cut,
    Copy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShelfPayload {
    Session(SessionState),
    Workspace {
        source_session: String,
        workspace: WorkspaceState,
        terminals: Vec<TerminalSpec>,
    },
    Window {
        source_session: String,
        source_ws_idx: usize,
        window: WindowState,
        terminals: Vec<TerminalSpec>,
    },
    Pane {
        source_session: String,
        pane: PaneState,
        terminal: TerminalSpec,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShelfState {
    pub mode: ShelfMode,
    pub items: Vec<ShelfPayload>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VimcpKind {
    View,
    Block,
    Terminal,
}

impl VimcpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            VimcpKind::View => "view",
            VimcpKind::Block => "block",
            VimcpKind::Terminal => "terminal",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "view" => Some(VimcpKind::View),
            "block" => Some(VimcpKind::Block),
            "terminal" => Some(VimcpKind::Terminal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VimcpPresence {
    pub kind: VimcpKind,
    pub cursor_x: u16,
    pub cursor_y: usize,
    pub anchor: Option<(u16, usize)>,
    pub rectangular: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SearchColumn {
    Name,
    Location,
    Content,
}

impl SearchColumn {
    pub fn index(self) -> usize {
        match self {
            SearchColumn::Name => 0,
            SearchColumn::Location => 1,
            SearchColumn::Content => 2,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SearchColumn::Name => "name",
            SearchColumn::Location => "location",
            SearchColumn::Content => "content",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "name" => Some(SearchColumn::Name),
            "location" => Some(SearchColumn::Location),
            "content" => Some(SearchColumn::Content),
            _ => None,
        }
    }

    pub fn left(self) -> Self {
        match self {
            SearchColumn::Name => SearchColumn::Name,
            SearchColumn::Location => SearchColumn::Name,
            SearchColumn::Content => SearchColumn::Location,
        }
    }

    pub fn right(self) -> Self {
        match self {
            SearchColumn::Name => SearchColumn::Location,
            SearchColumn::Location => SearchColumn::Content,
            SearchColumn::Content => SearchColumn::Content,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPopupPresence {
    pub open: bool,
    pub query: String,
    pub browsing: bool,
    pub column: SearchColumn,
    pub cursors: [usize; 3],
}

impl Default for SearchPopupPresence {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            browsing: false,
            column: SearchColumn::Name,
            cursors: [0, 0, 0],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DirectSurface {
    NativeNav,
    FsNav,
    LsAll,
    Visits,
}

impl DirectSurface {
    pub fn as_str(self) -> &'static str {
        match self {
            DirectSurface::NativeNav => "native",
            DirectSurface::FsNav => "fs",
            DirectSurface::LsAll => "ls-all",
            DirectSurface::Visits => "visits",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "native" => Some(DirectSurface::NativeNav),
            "fs" => Some(DirectSurface::FsNav),
            "ls-all" => Some(DirectSurface::LsAll),
            "visits" => Some(DirectSurface::Visits),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientPresence {
    pub id: String,
    pub session: String,
    pub profile: Option<String>,
    /// Open edge drawers ordered back-to-front (last element is the front drawer receiving input).
    pub open_drawers: Vec<Edge>,
    pub direct_surface: Option<DirectSurface>,
    pub pane_fullscreen: bool,
    pub help_open: bool,
    pub navigation: bool,
    pub active_nav_tab: usize, // 1-based
    pub nav_tabs: Vec<NavTab>,
    pub nav_list: LsAllState,
    pub ls_all: LsAllState,
    pub visits: VisitsState,
    pub shelf: Option<ShelfState>,
    pub vimcp: Option<VimcpPresence>,
    pub search_popup: SearchPopupPresence,
    pub message: Option<String>,
}

impl ClientPresence {
    pub fn new(id: String, session: String, profile: Option<String>) -> Self {
        Self {
            id,
            session,
            profile,
            open_drawers: Vec::new(),
            direct_surface: None,
            pane_fullscreen: false,
            help_open: false,
            navigation: false,
            active_nav_tab: 1,
            nav_tabs: vec![NavTab::default()],
            nav_list: LsAllState::default(),
            ls_all: LsAllState::default(),
            visits: VisitsState::default(),
            shelf: None,
            vimcp: None,
            search_popup: SearchPopupPresence::default(),
            message: None,
        }
    }

    pub fn front_drawer(&self) -> Option<Edge> {
        self.open_drawers.last().copied()
    }

    pub fn toggle_drawer(&mut self, edge: Edge) {
        if self.front_drawer() == Some(edge) {
            self.open_drawers.retain(|&e| e != edge);
        } else {
            self.open_drawers.retain(|&e| e != edge);
            self.open_drawers.push(edge);
        }
    }

    pub fn raise_drawer(&mut self, edge: Edge) {
        self.open_drawers.retain(|&e| e != edge);
        self.open_drawers.push(edge);
    }

    pub fn current_nav_tab(&self) -> &NavTab {
        let idx = self
            .active_nav_tab
            .saturating_sub(1)
            .min(self.nav_tabs.len().saturating_sub(1));
        &self.nav_tabs[idx]
    }

    pub fn current_nav_tab_mut(&mut self) -> &mut NavTab {
        if self.nav_tabs.is_empty() {
            self.nav_tabs.push(NavTab::default());
            self.active_nav_tab = 1;
        }
        let idx = self
            .active_nav_tab
            .saturating_sub(1)
            .min(self.nav_tabs.len() - 1);
        &mut self.nav_tabs[idx]
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogState {
    pub sessions: Vec<String>,
    pub containers: ContainerDefaults,
    pub activities: CatalogActivities,
    pub clients: Vec<ClientPresence>,
}
