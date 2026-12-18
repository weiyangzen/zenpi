//! Headless Agent Dashboard & Unicode Relation DAG renderer (`ZPT-003`).
//!
//! Consumes `AgentGraphSnapshot` v1 (`crate::synergy::agent_graph`) plus optional
//! transport-agnostic `RemoteHostSummary` reconnect badges (`crate::synergy`):
//! - **Top Summary Telemetry Bar**: live counts (`total`, `running`,
//!   `waiting_approval`, `red`, `disconnected`, `cards`, `dag`), optional
//!   `rss_mib` / `tokens` telemetry, clickable filter chips (`All | Running |
//!   Attention | Linked | Standalone`), and remote host reconnect banner.
//! - **Independent Agents Grid**: isolated nodes (`deg == 0`) rendered as
//!   equal-height rounded Bento cards with status dots, role/host/worktree tag,
//!   summary, `!N` approval badge, and selection highlight.
//! - **Connected Relation DAG Canvas**: `|V| >= 2` components rendered from
//!   deterministic Sugiyama ranks/orders with bitmask-merged orthogonal Unicode
//!   box-drawing, edge-kind colors and legend (`spawn`, `depends_on`, `handoff`,
//!   `worktree_of`, `shared_goal`), cycle back-edge `[CYCLE]` markers, pan/scroll,
//!   and ASCII / `NO_COLOR` fallback.
//! - **Interactive Selection & Peek/Action Drawer**: keyboard/Tab/j/k/mouse
//!   navigation (`DashboardHitMap`), Enter opens the inline drawer with full
//!   node metadata, live tail lines, pending approval hash/prompt (warning on
//!   `stale_preview`), and structured `DashboardAction` events (`Peek`,
//!   `Attach`, `Approve`, `Deny`, `Steer`, `Retry`, `Cancel`).
//!
//! All styling resolves exclusively through [`TuiTheme`] and [`DesignTokens`].

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::StatefulWidget;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::synergy::agent_graph::{
    AgentEdgeKind, AgentGraphSnapshot, AgentKind, AgentNodeDto, AgentRuntimeMode, AgentStatus,
    DagClusterLayout, DagNodeLayout, PartitionedAgentGraph, partition_agent_graph,
};
use crate::synergy::bento::{DashboardFilter, DashboardLayoutSpec};
use crate::synergy::tokens::ColorDepth;
use crate::synergy::{ConnectionPhase, RemoteHostSummary};
use crate::tui::chrome::truncate_end_width;
use crate::tui::theme::{
    BadgeKind, StatusTone, TuiTheme, ascii_border_set, heavy_focus_border_set, rounded_border_set,
};

/// Ordered filter chip set matching [`DashboardFilter`].
pub const DASHBOARD_FILTERS: [DashboardFilter; 5] = [
    DashboardFilter::All,
    DashboardFilter::Running,
    DashboardFilter::Attention,
    DashboardFilter::Linked,
    DashboardFilter::Standalone,
];

/// All edge kinds displayed in the DAG canvas legend.
pub const EDGE_LEGEND_KINDS: [AgentEdgeKind; 5] = [
    AgentEdgeKind::Spawn,
    AgentEdgeKind::DependsOn,
    AgentEdgeKind::Handoff,
    AgentEdgeKind::WorktreeOf,
    AgentEdgeKind::SharedGoal,
];

const BIT_UP: u8 = 0b0001;
const BIT_DOWN: u8 = 0b0010;
const BIT_LEFT: u8 = 0b0100;
const BIT_RIGHT: u8 = 0b1000;

const DAG_NODE_H: u16 = 4;
const DAG_NODE_GAP_X: u16 = 4;
const DAG_CLUSTER_GAP_Y: u16 = 1;
const MAX_PAN_SCROLL: u16 = 4096;

/// Optional host memory and token usage telemetry shown in the summary bar.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DashboardTelemetry {
    pub rss_mib: Option<f64>,
    pub tokens: Option<u64>,
}

impl DashboardTelemetry {
    pub const fn new(rss_mib: Option<f64>, tokens: Option<u64>) -> Self {
        Self { rss_mib, tokens }
    }
}

/// Aggregated counts rendered in the top summary bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DashboardSummary {
    pub total: usize,
    pub running: usize,
    pub waiting_approval: usize,
    pub red: usize,
    pub disconnected: usize,
    pub remote_disconnected: usize,
    pub idle: usize,
    pub green: usize,
    pub cards: usize,
    pub dag_clusters: usize,
    pub dag_nodes: usize,
    pub cycles: usize,
    pub attention_total: u64,
}

impl DashboardSummary {
    /// Compute deterministic counters from a partitioned graph and remote hosts.
    pub fn compute(
        partitioned: &PartitionedAgentGraph,
        remote_hosts: &[RemoteHostSummary],
    ) -> Self {
        let mut s = Self {
            cards: partitioned.independent_cards.len(),
            dag_clusters: partitioned.dag_clusters.len(),
            ..Self::default()
        };
        let mut tally = |node: &AgentNodeDto| {
            s.total += 1;
            s.attention_total = s.attention_total.saturating_add(u64::from(node.attention));
            match node.status {
                AgentStatus::Running => s.running += 1,
                AgentStatus::WaitingApproval => s.waiting_approval += 1,
                AgentStatus::Red => s.red += 1,
                AgentStatus::Disconnected => s.disconnected += 1,
                AgentStatus::Idle => s.idle += 1,
                AgentStatus::Green => s.green += 1,
            }
        };
        for card in &partitioned.independent_cards {
            tally(card);
        }
        for cluster in &partitioned.dag_clusters {
            s.dag_nodes += cluster.nodes.len();
            if cluster.has_cycle {
                s.cycles += 1;
            }
            for node in &cluster.nodes {
                tally(&node.agent);
            }
        }
        for host in remote_hosts {
            if !matches!(host.phase, ConnectionPhase::Connected) {
                s.remote_disconnected += 1;
            }
        }
        s
    }
}

/// Pending approval challenge shown inside the Peek/Action Drawer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingApproval {
    pub request_id: String,
    pub preview_hash: String,
    pub prompt: String,
    pub stale_preview: bool,
}

impl PendingApproval {
    pub fn new(
        request_id: impl Into<String>,
        preview_hash: impl Into<String>,
        prompt: impl Into<String>,
        stale_preview: bool,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            preview_hash: preview_hash.into(),
            prompt: prompt.into(),
            stale_preview,
        }
    }
}

/// Live tail preview and optional pending approval for one agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentPreview {
    pub tail_lines: Vec<String>,
    pub pending_approval: Option<PendingApproval>,
}

impl AgentPreview {
    pub fn with_tail<I, S>(mut self, lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tail_lines = lines.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_approval(mut self, approval: PendingApproval) -> Self {
        self.pending_approval = Some(approval);
        self
    }
}

/// Interactive command buttons available inside the Peek/Action Drawer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DrawerAction {
    #[default]
    Peek,
    Attach,
    Approve,
    Deny,
    Steer,
    Retry,
    Cancel,
}

impl DrawerAction {
    pub const ALL: [Self; 7] = [
        Self::Peek,
        Self::Attach,
        Self::Approve,
        Self::Deny,
        Self::Steer,
        Self::Retry,
        Self::Cancel,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Peek => "Peek",
            Self::Attach => "Attach",
            Self::Approve => "Approve",
            Self::Deny => "Deny",
            Self::Steer => "Steer",
            Self::Retry => "Retry",
            Self::Cancel => "Cancel",
        }
    }

    pub const fn hotkey(self) -> char {
        match self {
            Self::Peek => 'p',
            Self::Attach => 'a',
            Self::Approve => 'y',
            Self::Deny => 'n',
            Self::Steer => 's',
            Self::Retry => 'r',
            Self::Cancel => 'x',
        }
    }

    fn from_hotkey(ch: char) -> Option<Self> {
        match ch.to_ascii_lowercase() {
            'p' => Some(Self::Peek),
            'a' => Some(Self::Attach),
            'y' => Some(Self::Approve),
            'n' => Some(Self::Deny),
            's' => Some(Self::Steer),
            'r' => Some(Self::Retry),
            'x' => Some(Self::Cancel),
            _ => None,
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|a| *a == self).unwrap_or(0)
    }

    fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let next = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::ALL[next]
    }
}

/// Structured events emitted by keyboard and mouse interactions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DashboardAction {
    #[default]
    None,
    FilterChanged(DashboardFilter),
    SelectionChanged(String),
    DrawerOpened(String),
    DrawerClosed,
    Peek {
        agent_id: String,
    },
    Attach {
        agent_id: String,
        session_ref: Option<String>,
    },
    Approve {
        agent_id: String,
        request_id: Option<String>,
        preview_hash: Option<String>,
        stale_preview: bool,
    },
    Deny {
        agent_id: String,
        request_id: Option<String>,
        preview_hash: Option<String>,
    },
    Steer {
        agent_id: String,
    },
    Retry {
        agent_id: String,
    },
    Cancel {
        agent_id: String,
    },
    ReconnectHost {
        host_id: String,
    },
}

/// Hit-test target registered during rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DashboardHitTarget {
    FilterChip(DashboardFilter),
    AgentCard(String),
    DagNode(String),
    DrawerAction(DrawerAction),
    DrawerClose,
    RemoteHostBadge(String),
}

/// Screen rectangle paired with its interactive [`DashboardHitTarget`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DashboardHitBox {
    pub rect: Rect,
    pub target: DashboardHitTarget,
}

/// Exact cell hit-test map populated by [`render_dashboard`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DashboardHitMap {
    pub chips: Vec<DashboardHitBox>,
    pub host_badges: Vec<DashboardHitBox>,
    pub cards: Vec<DashboardHitBox>,
    pub dag_nodes: Vec<DashboardHitBox>,
    pub drawer_actions: Vec<DashboardHitBox>,
    pub drawer_close: Option<Rect>,
    pub drawer_rect: Option<Rect>,
    pub dag_viewport: Option<Rect>,
}

impl DashboardHitMap {
    pub fn clear(&mut self) {
        self.chips.clear();
        self.host_badges.clear();
        self.cards.clear();
        self.dag_nodes.clear();
        self.drawer_actions.clear();
        self.drawer_close = None;
        self.drawer_rect = None;
        self.dag_viewport = None;
    }

    /// Resolve a terminal `(col, row)` coordinate to the topmost target.
    pub fn hit_test(&self, col: u16, row: u16) -> Option<DashboardHitTarget> {
        if let Some(r) = self.drawer_close
            && contains_point(r, col, row)
        {
            return Some(DashboardHitTarget::DrawerClose);
        }
        for hb in &self.drawer_actions {
            if contains_point(hb.rect, col, row) {
                return Some(hb.target.clone());
            }
        }
        if let Some(dr) = self.drawer_rect
            && contains_point(dr, col, row)
        {
            return None;
        }
        for list in [&self.chips, &self.host_badges, &self.cards, &self.dag_nodes] {
            for hb in list {
                if contains_point(hb.rect, col, row) {
                    return Some(hb.target.clone());
                }
            }
        }
        None
    }

    pub fn rect_for_agent(&self, id: &str) -> Option<Rect> {
        self.cards
            .iter()
            .chain(self.dag_nodes.iter())
            .find(|hb| match &hb.target {
                DashboardHitTarget::AgentCard(a) | DashboardHitTarget::DagNode(a) => a == id,
                _ => false,
            })
            .map(|hb| hb.rect)
    }

    pub fn rect_for_chip(&self, filter: DashboardFilter) -> Option<Rect> {
        self.chips
            .iter()
            .find(|hb| hb.target == DashboardHitTarget::FilterChip(filter))
            .map(|hb| hb.rect)
    }

    pub fn rect_for_drawer_action(&self, action: DrawerAction) -> Option<Rect> {
        self.drawer_actions
            .iter()
            .find(|hb| hb.target == DashboardHitTarget::DrawerAction(action))
            .map(|hb| hb.rect)
    }

    pub fn rect_for_host_badge(&self, host_id: &str) -> Option<Rect> {
        self.host_badges
            .iter()
            .find(|hb| hb.target == DashboardHitTarget::RemoteHostBadge(host_id.to_owned()))
            .map(|hb| hb.rect)
    }
}

/// Interactive state for the Headless Agent Dashboard & Relation DAG.
#[derive(Clone, Debug, PartialEq)]
pub struct DashboardState {
    snapshot: AgentGraphSnapshot,
    partitioned: PartitionedAgentGraph,
    remote_hosts: Vec<RemoteHostSummary>,
    telemetry: Option<DashboardTelemetry>,
    previews: BTreeMap<String, AgentPreview>,
    filter: DashboardFilter,
    selected_agent: Option<String>,
    drawer_open: bool,
    focused_action: DrawerAction,
    scroll_x: u16,
    scroll_y: u16,
    unicode: bool,
    headless_suspend_vt: bool,
}

impl Default for DashboardState {
    fn default() -> Self {
        Self::new(AgentGraphSnapshot::default())
    }
}

impl DashboardState {
    /// Construct state from an [`AgentGraphSnapshot`] v1, selecting the first visible agent.
    pub fn new(snapshot: AgentGraphSnapshot) -> Self {
        let partitioned = partition_agent_graph(&snapshot);
        let mut state = Self {
            snapshot,
            partitioned,
            remote_hosts: Vec::new(),
            telemetry: None,
            previews: BTreeMap::new(),
            filter: DashboardFilter::All,
            selected_agent: None,
            drawer_open: false,
            focused_action: DrawerAction::Peek,
            scroll_x: 0,
            scroll_y: 0,
            unicode: true,
            headless_suspend_vt: true,
        };
        state.ensure_valid_selection();
        state
    }

    pub fn with_remote_hosts(mut self, hosts: Vec<RemoteHostSummary>) -> Self {
        self.remote_hosts = hosts;
        self
    }

    pub fn with_telemetry(mut self, telemetry: DashboardTelemetry) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    pub fn with_unicode(mut self, unicode: bool) -> Self {
        self.unicode = unicode;
        self
    }

    pub fn with_preview(mut self, agent_id: impl Into<String>, preview: AgentPreview) -> Self {
        self.previews.insert(agent_id.into(), preview);
        self
    }

    pub fn snapshot(&self) -> &AgentGraphSnapshot {
        &self.snapshot
    }

    pub fn partitioned(&self) -> &PartitionedAgentGraph {
        &self.partitioned
    }

    pub fn remote_hosts(&self) -> &[RemoteHostSummary] {
        &self.remote_hosts
    }

    pub const fn telemetry(&self) -> Option<DashboardTelemetry> {
        self.telemetry
    }

    pub const fn filter(&self) -> DashboardFilter {
        self.filter
    }

    pub fn selected_agent(&self) -> Option<&str> {
        self.selected_agent.as_deref()
    }

    pub const fn drawer_open(&self) -> bool {
        self.drawer_open
    }

    pub const fn focused_action(&self) -> DrawerAction {
        self.focused_action
    }

    pub const fn scroll_offset(&self) -> (u16, u16) {
        (self.scroll_x, self.scroll_y)
    }

    pub const fn unicode(&self) -> bool {
        self.unicode
    }

    pub const fn headless_suspend_vt(&self) -> bool {
        self.headless_suspend_vt
    }

    pub fn preview(&self, agent_id: &str) -> Option<&AgentPreview> {
        self.previews.get(agent_id)
    }

    /// Replace the snapshot and re-partition while preserving valid selection.
    pub fn set_snapshot(&mut self, snapshot: AgentGraphSnapshot) {
        self.partitioned = partition_agent_graph(&snapshot);
        self.snapshot = snapshot;
        self.ensure_valid_selection();
    }

    pub fn set_remote_hosts(&mut self, hosts: Vec<RemoteHostSummary>) {
        self.remote_hosts = hosts;
    }

    pub fn set_telemetry(&mut self, telemetry: Option<DashboardTelemetry>) {
        self.telemetry = telemetry;
    }

    pub fn set_preview(&mut self, agent_id: impl Into<String>, preview: AgentPreview) {
        self.previews.insert(agent_id.into(), preview);
    }

    pub fn set_unicode(&mut self, unicode: bool) {
        self.unicode = unicode;
    }

    pub fn set_filter(&mut self, filter: DashboardFilter) {
        self.filter = filter;
        self.ensure_valid_selection();
    }

    /// Export serializable view settings compatible with `BentoLayoutSpec`.
    pub fn to_layout_spec(&self) -> DashboardLayoutSpec {
        DashboardLayoutSpec {
            filter: self.filter,
            selected_agent: self.selected_agent.clone(),
            headless_suspend_vt: self.headless_suspend_vt,
        }
    }

    /// Apply persisted settings from `DashboardLayoutSpec`.
    pub fn apply_layout_spec(&mut self, spec: &DashboardLayoutSpec) {
        self.filter = spec.filter;
        self.headless_suspend_vt = spec.headless_suspend_vt;
        self.selected_agent = spec.selected_agent.clone();
        self.ensure_valid_selection();
    }

    /// Computed summary counters across all nodes and remote hosts.
    pub fn summary(&self) -> DashboardSummary {
        DashboardSummary::compute(&self.partitioned, &self.remote_hosts)
    }

    /// Independent (`deg == 0`) agents visible under the active filter.
    pub fn visible_cards(&self) -> Vec<&AgentNodeDto> {
        match self.filter {
            DashboardFilter::Linked => Vec::new(),
            DashboardFilter::Standalone | DashboardFilter::All => {
                self.partitioned.independent_cards.iter().collect()
            }
            DashboardFilter::Running | DashboardFilter::Attention => self
                .partitioned
                .independent_cards
                .iter()
                .filter(|n| node_matches_filter(n, self.filter))
                .collect(),
        }
    }

    /// Connected DAG clusters (`|V| >= 2`) visible under the active filter.
    ///
    /// For status filters (`Running`, `Attention`), clusters containing at
    /// least one matching node remain intact so parent/child context stays legible.
    pub fn visible_clusters(&self) -> Vec<&DagClusterLayout> {
        match self.filter {
            DashboardFilter::Standalone => Vec::new(),
            DashboardFilter::Linked | DashboardFilter::All => {
                self.partitioned.dag_clusters.iter().collect()
            }
            DashboardFilter::Running | DashboardFilter::Attention => self
                .partitioned
                .dag_clusters
                .iter()
                .filter(|c| {
                    c.nodes
                        .iter()
                        .any(|n| node_matches_filter(&n.agent, self.filter))
                })
                .collect(),
        }
    }

    /// Deterministic keyboard navigation order across visible cards and DAG nodes.
    pub fn visible_order(&self) -> Vec<String> {
        let mut order: Vec<String> = self
            .visible_cards()
            .into_iter()
            .map(|a| a.id.clone())
            .collect();
        for cluster in self.visible_clusters() {
            let mut nodes: Vec<&DagNodeLayout> = cluster.nodes.iter().collect();
            nodes.sort_by_key(|n| (n.rank, n.order, n.agent.id.as_str()));
            let strict_status = matches!(
                self.filter,
                DashboardFilter::Running | DashboardFilter::Attention
            );
            for n in nodes {
                if !strict_status || node_matches_filter(&n.agent, self.filter) {
                    order.push(n.agent.id.clone());
                }
            }
        }
        order
    }

    /// Look up any node DTO in the partitioned graph by ID.
    pub fn find_agent(&self, id: &str) -> Option<&AgentNodeDto> {
        if let Some(card) = self
            .partitioned
            .independent_cards
            .iter()
            .find(|c| c.id == id)
        {
            return Some(card);
        }
        for c in &self.partitioned.dag_clusters {
            if let Some(n) = c.nodes.iter().find(|n| n.agent.id == id) {
                return Some(&n.agent);
            }
        }
        None
    }

    /// Select an agent by ID if present in the graph.
    pub fn select_agent(&mut self, id: impl Into<String>) -> bool {
        let target = id.into();
        if self.find_agent(&target).is_some() {
            self.selected_agent = Some(target);
            true
        } else {
            false
        }
    }

    pub fn open_drawer(&mut self) -> DashboardAction {
        self.ensure_valid_selection();
        if let Some(id) = self.selected_agent.clone() {
            self.drawer_open = true;
            DashboardAction::DrawerOpened(id)
        } else {
            DashboardAction::None
        }
    }

    pub fn close_drawer(&mut self) -> DashboardAction {
        if self.drawer_open {
            self.drawer_open = false;
            DashboardAction::DrawerClosed
        } else {
            DashboardAction::None
        }
    }

    pub fn scroll_by(&mut self, dx: i32, dy: i32) {
        self.scroll_x = add_signed_clamped(self.scroll_x, dx, MAX_PAN_SCROLL);
        self.scroll_y = add_signed_clamped(self.scroll_y, dy, MAX_PAN_SCROLL);
    }

    pub fn reset_scroll(&mut self) {
        self.scroll_x = 0;
        self.scroll_y = 0;
    }

    /// Handle keyboard navigation, filter chips, pan/scroll, and drawer actions.
    pub fn handle_key(&mut self, key: KeyEvent) -> DashboardAction {
        if self.drawer_open {
            return self.handle_drawer_key(key);
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => self.cycle_selection(1),
            KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => self.cycle_selection(-1),
            KeyCode::Right if shift => {
                self.scroll_by(4, 0);
                DashboardAction::None
            }
            KeyCode::Left if shift => {
                self.scroll_by(-4, 0);
                DashboardAction::None
            }
            KeyCode::Char('L') => {
                self.scroll_by(4, 0);
                DashboardAction::None
            }
            KeyCode::Char('H') => {
                self.scroll_by(-4, 0);
                DashboardAction::None
            }
            KeyCode::Char('J') => {
                self.scroll_by(0, 2);
                DashboardAction::None
            }
            KeyCode::Char('K') => {
                self.scroll_by(0, -2);
                DashboardAction::None
            }
            KeyCode::Right | KeyCode::Char('l') => self.cycle_selection(1),
            KeyCode::Left | KeyCode::Char('h') => self.cycle_selection(-1),
            KeyCode::Home => {
                self.reset_scroll();
                DashboardAction::None
            }
            KeyCode::Enter => self.open_drawer(),
            KeyCode::Char('1') => self.apply_filter_action(DashboardFilter::All),
            KeyCode::Char('2') => self.apply_filter_action(DashboardFilter::Running),
            KeyCode::Char('3') => self.apply_filter_action(DashboardFilter::Attention),
            KeyCode::Char('4') => self.apply_filter_action(DashboardFilter::Linked),
            KeyCode::Char('5') => self.apply_filter_action(DashboardFilter::Standalone),
            _ => DashboardAction::None,
        }
    }

    /// Handle pointer clicks and DAG wheel scrolling against `hit_map`.
    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        hit_map: &DashboardHitMap,
    ) -> DashboardAction {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(target) = hit_map.hit_test(mouse.column, mouse.row) else {
                    return DashboardAction::None;
                };
                match target {
                    DashboardHitTarget::FilterChip(f) => self.apply_filter_action(f),
                    DashboardHitTarget::AgentCard(id) | DashboardHitTarget::DagNode(id) => {
                        if self.selected_agent.as_deref() == Some(id.as_str()) {
                            self.open_drawer()
                        } else {
                            self.selected_agent = Some(id.clone());
                            DashboardAction::SelectionChanged(id)
                        }
                    }
                    DashboardHitTarget::DrawerAction(act) => {
                        self.focused_action = act;
                        self.emit_drawer_action(act)
                    }
                    DashboardHitTarget::DrawerClose => self.close_drawer(),
                    DashboardHitTarget::RemoteHostBadge(host_id) => {
                        DashboardAction::ReconnectHost { host_id }
                    }
                }
            }
            MouseEventKind::ScrollDown => {
                if hit_map
                    .dag_viewport
                    .is_some_and(|r| contains_point(r, mouse.column, mouse.row))
                {
                    self.scroll_by(0, 2);
                }
                DashboardAction::None
            }
            MouseEventKind::ScrollUp => {
                if hit_map
                    .dag_viewport
                    .is_some_and(|r| contains_point(r, mouse.column, mouse.row))
                {
                    self.scroll_by(0, -2);
                }
                DashboardAction::None
            }
            MouseEventKind::ScrollRight => {
                if hit_map
                    .dag_viewport
                    .is_some_and(|r| contains_point(r, mouse.column, mouse.row))
                {
                    self.scroll_by(4, 0);
                }
                DashboardAction::None
            }
            MouseEventKind::ScrollLeft => {
                if hit_map
                    .dag_viewport
                    .is_some_and(|r| contains_point(r, mouse.column, mouse.row))
                {
                    self.scroll_by(-4, 0);
                }
                DashboardAction::None
            }
            _ => DashboardAction::None,
        }
    }

    fn handle_drawer_key(&mut self, key: KeyEvent) -> DashboardAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_drawer(),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.focused_action = self.focused_action.step(1);
                DashboardAction::None
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.focused_action = self.focused_action.step(-1);
                DashboardAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => self.cycle_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.cycle_selection(-1),
            KeyCode::Enter => self.emit_drawer_action(self.focused_action),
            KeyCode::Char(ch) => {
                if let Some(act) = DrawerAction::from_hotkey(ch) {
                    self.focused_action = act;
                    self.emit_drawer_action(act)
                } else {
                    DashboardAction::None
                }
            }
            _ => DashboardAction::None,
        }
    }

    fn emit_drawer_action(&self, action: DrawerAction) -> DashboardAction {
        let Some(agent_id) = self.selected_agent.clone() else {
            return DashboardAction::None;
        };
        let agent = self.find_agent(&agent_id);
        let approval = self
            .previews
            .get(&agent_id)
            .and_then(|p| p.pending_approval.as_ref());
        match action {
            DrawerAction::Peek => DashboardAction::Peek { agent_id },
            DrawerAction::Attach => DashboardAction::Attach {
                agent_id,
                session_ref: agent.and_then(|a| a.session_ref.clone()),
            },
            DrawerAction::Approve => DashboardAction::Approve {
                agent_id,
                request_id: approval.map(|a| a.request_id.clone()),
                preview_hash: approval.map(|a| a.preview_hash.clone()),
                stale_preview: approval.is_some_and(|a| a.stale_preview),
            },
            DrawerAction::Deny => DashboardAction::Deny {
                agent_id,
                request_id: approval.map(|a| a.request_id.clone()),
                preview_hash: approval.map(|a| a.preview_hash.clone()),
            },
            DrawerAction::Steer => DashboardAction::Steer { agent_id },
            DrawerAction::Retry => DashboardAction::Retry { agent_id },
            DrawerAction::Cancel => DashboardAction::Cancel { agent_id },
        }
    }

    fn apply_filter_action(&mut self, filter: DashboardFilter) -> DashboardAction {
        self.set_filter(filter);
        DashboardAction::FilterChanged(filter)
    }

    fn cycle_selection(&mut self, delta: isize) -> DashboardAction {
        let order = self.visible_order();
        if order.is_empty() {
            self.selected_agent = None;
            return DashboardAction::None;
        }
        let next = match self
            .selected_agent
            .as_deref()
            .and_then(|id| order.iter().position(|x| x == id))
        {
            Some(idx) => {
                let len = order.len() as isize;
                (idx as isize + delta).rem_euclid(len) as usize
            }
            None => 0,
        };
        let id = order[next].clone();
        self.selected_agent = Some(id.clone());
        DashboardAction::SelectionChanged(id)
    }

    fn ensure_valid_selection(&mut self) {
        let order = self.visible_order();
        if order.is_empty() {
            if self.selected_agent.is_some() {
                self.selected_agent = None;
                self.drawer_open = false;
            }
            return;
        }
        let valid = self
            .selected_agent
            .as_deref()
            .is_some_and(|id| order.iter().any(|x| x == id));
        if !valid {
            self.selected_agent = Some(order[0].clone());
        }
    }
}

/// Ratatui [`StatefulWidget`] wrapper around [`render_dashboard`].
pub struct DashboardWidget<'a> {
    pub state: &'a DashboardState,
    pub theme: &'a TuiTheme,
}

impl<'a> DashboardWidget<'a> {
    pub const fn new(state: &'a DashboardState, theme: &'a TuiTheme) -> Self {
        Self { state, theme }
    }
}

impl StatefulWidget for DashboardWidget<'_> {
    type State = DashboardHitMap;

    fn render(self, area: Rect, buf: &mut Buffer, hit_map: &mut Self::State) {
        render_dashboard(self.state, self.theme, area, buf, hit_map);
    }
}

/// Render the full Headless Agent Dashboard & Unicode Relation DAG into `buf`.
pub fn render_dashboard(
    state: &DashboardState,
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    hit_map: &mut DashboardHitMap,
) {
    hit_map.clear();
    if area.width == 0 || area.height == 0 {
        return;
    }

    fill_rect(buf, area, theme.canvas_style());
    let summary = state.summary();

    let disconnected_hosts: Vec<&RemoteHostSummary> = state
        .remote_hosts
        .iter()
        .filter(|h| !matches!(h.phase, ConnectionPhase::Connected))
        .collect();

    let header_rows = render_header(
        state,
        &summary,
        &disconnected_hosts,
        theme,
        area,
        buf,
        hit_map,
    );
    if header_rows >= area.height {
        return;
    }

    let body = Rect::new(
        area.x,
        area.y.saturating_add(header_rows),
        area.width,
        area.height.saturating_sub(header_rows),
    );
    if body.width == 0 || body.height == 0 {
        return;
    }

    let (canvas_area, drawer_area) = if state.drawer_open
        && state.selected_agent.is_some()
        && body.width >= 32
        && body.height >= 8
    {
        split_for_drawer(body)
    } else {
        (body, None)
    };

    let cards = state.visible_cards();
    let clusters = state.visible_clusters();

    if cards.is_empty() && clusters.is_empty() {
        let msg = format!(
            "No matching agents for filter [{}]",
            filter_label(state.filter)
        );
        write_centered_dim(buf, canvas_area, &msg, theme, state.unicode);
    } else if clusters.is_empty() {
        render_cards_grid(state, &cards, theme, canvas_area, buf, hit_map);
    } else if cards.is_empty() {
        render_dag_canvas(state, &clusters, theme, canvas_area, buf, hit_map);
    } else {
        let card_h = card_height_for(canvas_area.height);
        let cols = grid_columns(canvas_area.width, cards.len());
        let needed_rows = cards.len().div_ceil(cols) as u16;
        let max_grid_h = (canvas_area.height.saturating_mul(45) / 100).max(card_h + 1);
        let desired_grid_h = 1u16.saturating_add(needed_rows.saturating_mul(card_h));
        let grid_h = desired_grid_h
            .min(max_grid_h)
            .min(canvas_area.height.saturating_sub(6));
        if grid_h >= 4 {
            let grid_rect = Rect::new(canvas_area.x, canvas_area.y, canvas_area.width, grid_h);
            let dag_rect = Rect::new(
                canvas_area.x,
                canvas_area.y.saturating_add(grid_h),
                canvas_area.width,
                canvas_area.height.saturating_sub(grid_h),
            );
            render_cards_grid(state, &cards, theme, grid_rect, buf, hit_map);
            render_dag_canvas(state, &clusters, theme, dag_rect, buf, hit_map);
        } else {
            render_dag_canvas(state, &clusters, theme, canvas_area, buf, hit_map);
        }
    }

    if let (Some(dr), Some(selected_id)) = (drawer_area, state.selected_agent.as_deref()) {
        render_drawer(state, selected_id, theme, dr, buf, hit_map);
    }
}

fn split_for_drawer(body: Rect) -> (Rect, Option<Rect>) {
    if body.width >= 104 {
        let drawer_w = ((u32::from(body.width) * 36) / 100).clamp(40, 56) as u16;
        let drawer_w = drawer_w.min(body.width.saturating_sub(32));
        let canvas = Rect::new(
            body.x,
            body.y,
            body.width.saturating_sub(drawer_w),
            body.height,
        );
        let drawer = Rect::new(canvas.right(), body.y, drawer_w, body.height);
        (canvas, Some(drawer))
    } else if body.height >= 16 {
        let drawer_h = (body.height / 2).clamp(8, 11);
        let canvas_h = body.height.saturating_sub(drawer_h);
        let canvas = Rect::new(body.x, body.y, body.width, canvas_h);
        let drawer = Rect::new(body.x, canvas.bottom(), body.width, drawer_h);
        (canvas, Some(drawer))
    } else {
        let drawer_h = body.height.min(7);
        let canvas = Rect::new(
            body.x,
            body.y,
            body.width,
            body.height.saturating_sub(drawer_h),
        );
        let drawer = Rect::new(body.x, canvas.bottom(), body.width, drawer_h);
        (canvas, Some(drawer))
    }
}

fn render_header(
    state: &DashboardState,
    summary: &DashboardSummary,
    disconnected_hosts: &[&RemoteHostSummary],
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    hit_map: &mut DashboardHitMap,
) -> u16 {
    let right = area.right();
    // Row 0: summary telemetry counts + optional RSS/tokens.
    fill_row(buf, area.x, area.y, area.width, theme.rail_style());
    let mut x = write_span(
        buf,
        area.x,
        area.y,
        right,
        " AGENTS ",
        theme.badge_style(BadgeKind::Mode),
    );
    x = x.saturating_add(1);

    let telemetry_text = format_telemetry(state.telemetry);
    let telemetry_w = UnicodeWidthStr::width(telemetry_text.as_str()) as u16;
    let counts_right = if telemetry_w > 0 && x.saturating_add(telemetry_w + 2) < right {
        let tx = right.saturating_sub(telemetry_w + 1);
        write_span(buf, tx, area.y, right, &telemetry_text, theme.chip_style());
        tx.saturating_sub(1)
    } else {
        right
    };

    let stats: [(String, Style); 7] = [
        (format!("total:{}", summary.total), theme.rail_style()),
        (
            format!("run:{}", summary.running),
            if summary.running > 0 {
                theme.status_style(StatusTone::Running)
            } else {
                theme.dim_style()
            },
        ),
        (
            format!("wait:{}", summary.waiting_approval),
            if summary.waiting_approval > 0 {
                theme.status_style(StatusTone::WaitingApproval)
            } else {
                theme.dim_style()
            },
        ),
        (
            format!("red:{}", summary.red),
            if summary.red > 0 {
                theme.status_style(StatusTone::Error)
            } else {
                theme.dim_style()
            },
        ),
        (
            format!("disc:{}", summary.disconnected),
            if summary.disconnected > 0 {
                theme.status_style(StatusTone::Warn)
            } else {
                theme.dim_style()
            },
        ),
        (format!("cards:{}", summary.cards), theme.rail_style()),
        (format!("dag:{}", summary.dag_clusters), theme.rail_style()),
    ];
    for (label, style) in stats {
        if x >= counts_right {
            break;
        }
        x = write_span(buf, x, area.y, counts_right, &label, style);
        x = x.saturating_add(1);
    }

    let mut rows = 1u16;
    if area.height < 2 {
        return rows;
    }

    // Row 1: clickable filter chips.
    let y1 = area.y.saturating_add(1);
    fill_row(buf, area.x, y1, area.width, theme.l2_style());
    let mut cx = area.x.saturating_add(1);
    for filter in DASHBOARD_FILTERS {
        let active = state.filter == filter;
        let label = format!(" {} ", filter_label(filter));
        let w = UnicodeWidthStr::width(label.as_str()) as u16;
        if cx.saturating_add(w) > right {
            break;
        }
        let style = theme.tab_style(active, false);
        let end = write_span(buf, cx, y1, right, &label, style);
        hit_map.chips.push(DashboardHitBox {
            rect: Rect::new(cx, y1, end.saturating_sub(cx), 1),
            target: DashboardHitTarget::FilterChip(filter),
        });
        cx = end.saturating_add(1);
    }
    rows = 2;

    // Optional Row 2: remote host reconnect/disconnect banner.
    if !disconnected_hosts.is_empty() && area.height >= 4 {
        let y2 = area.y.saturating_add(2);
        let banner_bg = theme.badge_style(BadgeKind::Warn);
        fill_row(buf, area.x, y2, area.width, banner_bg);
        let warn_mark = if state.unicode { "⚠ " } else { "! " };
        let mut hx = write_span(
            buf,
            area.x.saturating_add(1),
            y2,
            right,
            warn_mark,
            banner_bg,
        );
        for host in disconnected_hosts {
            let phase_txt = format_phase(host.phase);
            let badge = format!("[{} {} · Retry]", host.alias, phase_txt);
            let bw = UnicodeWidthStr::width(badge.as_str()) as u16;
            if hx >= right {
                break;
            }
            let clipped =
                truncate_end_width(&badge, usize::from(right.saturating_sub(hx)), state.unicode);
            let bstyle = match host.phase {
                ConnectionPhase::Failed => theme.badge_style(BadgeKind::Error),
                ConnectionPhase::HostKeyPrompt => theme.badge_style(BadgeKind::Attention),
                ConnectionPhase::Reconnecting { .. } => theme.badge_style(BadgeKind::Warn),
                _ => theme.badge_style(BadgeKind::Info),
            };
            let end = write_span(buf, hx, y2, right, &clipped, bstyle);
            let hit_w = end.saturating_sub(hx).max(bw.min(right.saturating_sub(hx)));
            if hit_w > 0 {
                hit_map.host_badges.push(DashboardHitBox {
                    rect: Rect::new(hx, y2, hit_w, 1),
                    target: DashboardHitTarget::RemoteHostBadge(host.id.clone()),
                });
            }
            hx = end.saturating_add(1);
        }
        rows = 3;
    }

    rows
}

fn render_cards_grid(
    state: &DashboardState,
    cards: &[&AgentNodeDto],
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    hit_map: &mut DashboardHitMap,
) {
    if area.width < 10 || area.height < 2 {
        return;
    }
    let header = format!(" Standalone Agents ({})", cards.len());
    write_span(
        buf,
        area.x,
        area.y,
        area.right(),
        &truncate_end_width(&header, usize::from(area.width), state.unicode),
        theme.pane_title_style(false),
    );
    let hint = "deg=0";
    let hw = UnicodeWidthStr::width(hint) as u16;
    if area.width > UnicodeWidthStr::width(header.as_str()) as u16 + hw + 2 {
        write_span(
            buf,
            area.right().saturating_sub(hw + 1),
            area.y,
            area.right(),
            hint,
            theme.dim_style(),
        );
    }

    let grid = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(1),
    );
    if grid.height < 3 {
        return;
    }

    let card_h = card_height_for(grid.height.saturating_add(1)).min(grid.height);
    let cols = grid_columns(grid.width, cards.len());
    let gap_x = 1u16;
    let total_gap = gap_x.saturating_mul(cols.saturating_sub(1) as u16);
    let card_w = grid.width.saturating_sub(total_gap) / cols as u16;
    if card_w < 10 {
        return;
    }

    for (idx, agent) in cards.iter().enumerate() {
        let row = (idx / cols) as u16;
        let col = (idx % cols) as u16;
        let y = grid.y.saturating_add(row.saturating_mul(card_h));
        if y.saturating_add(card_h) > grid.bottom() {
            break;
        }
        let x = grid.x.saturating_add(col.saturating_mul(card_w + gap_x));
        let rect = Rect::new(x, y, card_w, card_h);
        let selected = state.selected_agent.as_deref() == Some(agent.id.as_str());
        draw_agent_card(buf, rect, agent, selected, false, state.unicode, theme);
        hit_map.cards.push(DashboardHitBox {
            rect,
            target: DashboardHitTarget::AgentCard(agent.id.clone()),
        });
    }
}

fn draw_agent_card(
    buf: &mut Buffer,
    rect: Rect,
    agent: &AgentNodeDto,
    selected: bool,
    dimmed: bool,
    unicode: bool,
    theme: &TuiTheme,
) {
    if rect.width < 4 || rect.height < 3 {
        return;
    }
    let bset = if !unicode {
        ascii_border_set()
    } else if selected {
        heavy_focus_border_set()
    } else {
        rounded_border_set()
    };
    let mut border_style = theme.border_style(selected);
    let mut body_style = theme.surface_style();
    if dimmed && !selected {
        border_style = theme.dim_style();
        if theme.depth() != ColorDepth::Mono {
            border_style = border_style.bg(theme.resolve_color(theme.tokens().bg_surface));
        }
        body_style = theme.dim_style();
        if theme.depth() != ColorDepth::Mono {
            body_style = body_style.bg(theme.resolve_color(theme.tokens().bg_surface));
        }
    }

    fill_rect(buf, rect, body_style);
    draw_border_box(buf, rect, bset, border_style);

    let inner_x = rect.x.saturating_add(1);
    let inner_right = rect.right().saturating_sub(1);
    let inner_w = usize::from(inner_right.saturating_sub(inner_x));
    if inner_w == 0 {
        return;
    }

    // Line 1: status dot + label + right-aligned !N attention badge.
    let y1 = rect.y.saturating_add(1);
    let dot = status_glyph(agent.status, unicode);
    let dot_style = if dimmed && !selected {
        theme.dim_style()
    } else {
        theme.status_style(status_tone(agent.status))
    };
    let attn_text = if agent.attention > 0 {
        format!("!{}", agent.attention)
    } else {
        String::new()
    };
    let attn_w = UnicodeWidthStr::width(attn_text.as_str()) as u16;
    let label_right = if attn_w > 0 && inner_w > usize::from(attn_w) + 3 {
        let ax = inner_right.saturating_sub(attn_w);
        write_span(
            buf,
            ax,
            y1,
            inner_right,
            &attn_text,
            theme.badge_style(BadgeKind::Attention),
        );
        ax.saturating_sub(1)
    } else {
        inner_right
    };

    let mut lx = write_span(buf, inner_x, y1, label_right, dot, dot_style);
    lx = write_span(buf, lx, y1, label_right, " ", body_style);
    let title_w = usize::from(label_right.saturating_sub(lx));
    let title = truncate_end_width(&agent.label, title_w, unicode);
    let title_style = if selected {
        theme.pane_title_style(true)
    } else if dimmed {
        body_style
    } else {
        theme.pane_title_style(false)
    };
    write_span(buf, lx, y1, label_right, &title, title_style);

    // Line 2: kind · host/worktree tag.
    if rect.height >= 4 {
        let y2 = rect.y.saturating_add(2);
        let sep = if unicode { "·" } else { "/" };
        let meta = format!(
            "{} {sep} {}/{}",
            kind_short(agent.kind),
            agent.host,
            agent.worktree
        );
        let meta_clipped = truncate_end_width(&meta, inner_w, unicode);
        let meta_style = if theme.depth() == ColorDepth::Mono {
            theme.dim_style()
        } else {
            theme
                .dim_style()
                .bg(theme.resolve_color(theme.tokens().bg_surface))
        };
        write_span(buf, inner_x, y2, inner_right, &meta_clipped, meta_style);
    }

    // Line 3: summary (or status fallback) on full-height cards.
    if rect.height >= 5 {
        let y3 = rect.y.saturating_add(3);
        let text = if agent.summary.is_empty() {
            agent.status.as_str()
        } else {
            agent.summary.as_str()
        };
        let clipped = truncate_end_width(text, inner_w, unicode);
        write_span(buf, inner_x, y3, inner_right, &clipped, body_style);
    }
}

/// Virtual cell canvas supporting bitmask-merged orthogonal box drawing.
struct DagCanvas {
    w: usize,
    h: usize,
    masks: Vec<u8>,
    styles: Vec<Option<Style>>,
    chars: Vec<Option<(String, Style)>>,
    occupied: Vec<bool>,
}

impl DagCanvas {
    fn new(w: usize, h: usize) -> Self {
        let n = w.saturating_mul(h);
        Self {
            w,
            h,
            masks: vec![0; n],
            styles: vec![None; n],
            chars: vec![None; n],
            occupied: vec![false; n],
        }
    }

    fn idx(&self, x: usize, y: usize) -> Option<usize> {
        if x < self.w && y < self.h {
            Some(y * self.w + x)
        } else {
            None
        }
    }

    fn mark_box(&mut self, x0: usize, y0: usize, bw: usize, bh: usize) {
        for y in y0..y0.saturating_add(bh) {
            for x in x0..x0.saturating_add(bw) {
                if let Some(i) = self.idx(x, y) {
                    self.occupied[i] = true;
                }
            }
        }
    }

    fn add_bits(&mut self, x: usize, y: usize, bits: u8, style: Style) {
        if let Some(i) = self.idx(x, y)
            && !self.occupied[i]
        {
            self.masks[i] |= bits;
            let bold_incoming = style.add_modifier.contains(Modifier::BOLD);
            let replace = match self.styles[i] {
                None => true,
                Some(prev) => bold_incoming && !prev.add_modifier.contains(Modifier::BOLD),
            };
            if replace {
                self.styles[i] = Some(style);
            }
        }
    }

    fn draw_hline(&mut self, x0: usize, x1: usize, y: usize, style: Style) {
        let (lo, hi) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
        for x in lo..=hi {
            let mut b = 0u8;
            if x > lo {
                b |= BIT_LEFT;
            }
            if x < hi {
                b |= BIT_RIGHT;
            }
            if b == 0 {
                b = BIT_LEFT | BIT_RIGHT;
            }
            self.add_bits(x, y, b, style);
        }
    }

    fn draw_vline(&mut self, x: usize, y0: usize, y1: usize, style: Style) {
        let (lo, hi) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
        for y in lo..=hi {
            let mut b = 0u8;
            if y > lo {
                b |= BIT_UP;
            }
            if y < hi {
                b |= BIT_DOWN;
            }
            if b == 0 {
                b = BIT_UP | BIT_DOWN;
            }
            self.add_bits(x, y, b, style);
        }
    }

    fn draw_arrow(&mut self, x: usize, y: usize, glyph: &str, style: Style) {
        if let Some(i) = self.idx(x, y)
            && !self.occupied[i]
        {
            self.chars[i] = Some((glyph.to_owned(), style));
        }
    }

    fn try_write_label(&mut self, x: usize, y: usize, text: &str, style: Style) {
        let cols = UnicodeWidthStr::width(text);
        if cols == 0 || x.saturating_add(cols) > self.w || y >= self.h {
            return;
        }
        for c in x..x.saturating_add(cols) {
            if let Some(i) = self.idx(c, y)
                && (self.occupied[i] || self.chars[i].is_some())
            {
                return;
            }
        }
        let mut cx = x;
        for g in text.graphemes(true) {
            let gw = UnicodeWidthStr::width(g);
            if gw == 0 {
                continue;
            }
            if let Some(i) = self.idx(cx, y) {
                self.chars[i] = Some((g.to_owned(), style));
            }
            for pad in 1..gw {
                if let Some(i) = self.idx(cx + pad, y) {
                    self.chars[i] = Some((String::new(), style));
                }
            }
            cx += gw;
        }
    }

    fn blit(
        &self,
        buf: &mut Buffer,
        viewport: Rect,
        origin_y: usize,
        scroll_x: u16,
        scroll_y: u16,
        unicode: bool,
    ) {
        let sx = usize::from(scroll_x);
        let sy = usize::from(scroll_y);
        for y in 0..self.h {
            let vy = origin_y.saturating_add(y);
            if vy < sy {
                continue;
            }
            let dy = vy - sy;
            if dy >= usize::from(viewport.height) {
                break;
            }
            let screen_y = viewport.y.saturating_add(dy as u16);
            for x in 0..self.w {
                if x < sx {
                    continue;
                }
                let dx = x - sx;
                if dx >= usize::from(viewport.width) {
                    break;
                }
                let i = y * self.w + x;
                if self.occupied[i] {
                    continue;
                }
                let screen_x = viewport.x.saturating_add(dx as u16);
                if let Some((ref sym, style)) = self.chars[i] {
                    set_cell(buf, screen_x, screen_y, sym, style);
                } else if self.masks[i] != 0
                    && let Some(style) = self.styles[i]
                {
                    let sym = mask_to_glyph(self.masks[i], unicode);
                    set_cell(buf, screen_x, screen_y, sym, style);
                }
            }
        }
    }
}

struct PlacedNode<'a> {
    node: &'a DagNodeLayout,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

fn render_dag_canvas(
    state: &DashboardState,
    clusters: &[&DagClusterLayout],
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    hit_map: &mut DashboardHitMap,
) {
    if area.width < 12 || area.height < 4 {
        return;
    }

    // Legend row at the top of the DAG canvas.
    render_dag_legend(state, clusters.len(), theme, area, buf);

    let viewport = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(1),
    );
    hit_map.dag_viewport = Some(viewport);
    if viewport.width < 12 || viewport.height < 3 {
        return;
    }

    let node_w = usize::from(if viewport.width < 92 { 18u16 } else { 24u16 });
    let mut cursor_y = 0usize;
    let strict_status = matches!(
        state.filter,
        DashboardFilter::Running | DashboardFilter::Attention
    );

    for cluster in clusters {
        // Cluster header line (in virtual coordinates so it scrolls cleanly with the graph).
        let hdr_text = format!(
            "{} cluster: {} ({} nodes · {} ranks){}",
            if state.unicode { "▸" } else { ">" },
            cluster.cluster_id,
            cluster.nodes.len(),
            cluster.ranks,
            if cluster.has_cycle { " [CYCLE]" } else { "" },
        );
        if cursor_y >= usize::from(state.scroll_y) {
            let dy = cursor_y - usize::from(state.scroll_y);
            if dy < usize::from(viewport.height) {
                let sy = viewport.y.saturating_add(dy as u16);
                let clipped = slice_cols(
                    &hdr_text,
                    usize::from(state.scroll_x),
                    usize::from(viewport.width),
                );
                let hstyle = if cluster.has_cycle {
                    theme.warn_style().add_modifier(Modifier::BOLD)
                } else {
                    theme.pane_title_style(true)
                };
                write_span(buf, viewport.x, sy, viewport.right(), &clipped, hstyle);
            }
        }
        cursor_y = cursor_y.saturating_add(1);

        let (placed_nodes, canvas) = layout_and_draw_cluster(
            cluster,
            node_w,
            state.selected_agent.as_deref(),
            state.unicode,
            theme,
        );
        let cluster_origin_y = cursor_y;
        canvas.blit(
            buf,
            viewport,
            cluster_origin_y,
            state.scroll_x,
            state.scroll_y,
            state.unicode,
        );

        // Draw positioned node boxes clipped against the viewport & record hit boxes.
        for pn in &placed_nodes {
            let vx0 = pn.x;
            let vy0 = cluster_origin_y.saturating_add(pn.y);
            let sx = usize::from(state.scroll_x);
            let sy = usize::from(state.scroll_y);
            let vx1 = vx0.saturating_add(pn.w);
            let vy1 = vy0.saturating_add(pn.h);
            let fully_visible = vx0 >= sx
                && vy0 >= sy
                && (vx1 - sx) <= usize::from(viewport.width)
                && (vy1 - sy) <= usize::from(viewport.height);
            let selected = state.selected_agent.as_deref() == Some(pn.node.agent.id.as_str());
            let dimmed = strict_status && !node_matches_filter(&pn.node.agent, state.filter);

            if fully_visible {
                let rect = Rect::new(
                    viewport.x.saturating_add((vx0 - sx) as u16),
                    viewport.y.saturating_add((vy0 - sy) as u16),
                    pn.w as u16,
                    pn.h as u16,
                );
                draw_agent_card(
                    buf,
                    rect,
                    &pn.node.agent,
                    selected,
                    dimmed,
                    state.unicode,
                    theme,
                );
                hit_map.dag_nodes.push(DashboardHitBox {
                    rect,
                    target: DashboardHitTarget::DagNode(pn.node.agent.id.clone()),
                });
            } else {
                // Clip node rendering row-by-row onto a scratch box so scrolled partial nodes stay crisp.
                let clipped_hit = draw_clipped_dag_node(
                    buf,
                    viewport,
                    vx0,
                    vy0,
                    pn,
                    sx,
                    sy,
                    selected,
                    dimmed,
                    state.unicode,
                    theme,
                );
                if let Some(rect) = clipped_hit {
                    hit_map.dag_nodes.push(DashboardHitBox {
                        rect,
                        target: DashboardHitTarget::DagNode(pn.node.agent.id.clone()),
                    });
                }
            }
        }

        cursor_y = cursor_y
            .saturating_add(canvas.h)
            .saturating_add(usize::from(DAG_CLUSTER_GAP_Y));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_clipped_dag_node(
    buf: &mut Buffer,
    viewport: Rect,
    vx0: usize,
    vy0: usize,
    pn: &PlacedNode<'_>,
    scroll_x: usize,
    scroll_y: usize,
    selected: bool,
    dimmed: bool,
    unicode: bool,
    theme: &TuiTheme,
) -> Option<Rect> {
    let vx1 = vx0.saturating_add(pn.w);
    let vy1 = vy0.saturating_add(pn.h);
    let vis_x0 = vx0.max(scroll_x);
    let vis_y0 = vy0.max(scroll_y);
    let vis_x1 = vx1.min(scroll_x.saturating_add(usize::from(viewport.width)));
    let vis_y1 = vy1.min(scroll_y.saturating_add(usize::from(viewport.height)));
    if vis_x0 >= vis_x1 || vis_y0 >= vis_y1 {
        return None;
    }

    let mut scratch = Buffer::empty(Rect::new(0, 0, pn.w as u16, pn.h as u16));
    draw_agent_card(
        &mut scratch,
        Rect::new(0, 0, pn.w as u16, pn.h as u16),
        &pn.node.agent,
        selected,
        dimmed,
        unicode,
        theme,
    );

    for vy in vis_y0..vis_y1 {
        let local_y = (vy - vy0) as u16;
        let dst_y = viewport.y.saturating_add((vy - scroll_y) as u16);
        for vx in vis_x0..vis_x1 {
            let local_x = (vx - vx0) as u16;
            let dst_x = viewport.x.saturating_add((vx - scroll_x) as u16);
            if let (Some(src), Some(dst)) = (
                scratch.cell((local_x, local_y)),
                buf.cell_mut((dst_x, dst_y)),
            ) {
                *dst = src.clone();
            }
        }
    }

    Some(Rect::new(
        viewport.x.saturating_add((vis_x0 - scroll_x) as u16),
        viewport.y.saturating_add((vis_y0 - scroll_y) as u16),
        (vis_x1 - vis_x0) as u16,
        (vis_y1 - vis_y0) as u16,
    ))
}

fn render_dag_legend(
    state: &DashboardState,
    cluster_count: usize,
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
) {
    let right = area.right();
    fill_row(buf, area.x, area.y, area.width, theme.l2_style());
    let title = format!(" DAG ({cluster_count}) ");
    let mut x = write_span(
        buf,
        area.x,
        area.y,
        right,
        &title,
        theme.pane_title_style(true),
    );
    let arrow = if state.unicode { "──▶" } else { "-->" };
    for kind in EDGE_LEGEND_KINDS {
        if x.saturating_add(4) >= right {
            break;
        }
        let style = edge_style(kind, false, false, theme);
        x = write_span(buf, x, area.y, right, " ", theme.l2_style());
        x = write_span(buf, x, area.y, right, arrow, style);
        x = write_span(buf, x, area.y, right, " ", theme.l2_style());
        x = write_span(buf, x, area.y, right, kind.as_str(), theme.dim_style());
    }
    let cyc_label = " [CYCLE]";
    let cw = UnicodeWidthStr::width(cyc_label) as u16;
    if x.saturating_add(cw + 1) < right {
        x = write_span(
            buf,
            x,
            area.y,
            right,
            cyc_label,
            theme.warn_style().add_modifier(Modifier::BOLD),
        );
    }
    if state.scroll_x > 0 || state.scroll_y > 0 {
        let pan = format!("pan:{},{} ", state.scroll_x, state.scroll_y);
        let pw = UnicodeWidthStr::width(pan.as_str()) as u16;
        if x.saturating_add(pw + 1) <= right {
            write_span(
                buf,
                right.saturating_sub(pw),
                area.y,
                right,
                &pan,
                theme.chip_style(),
            );
        }
    }
}

fn layout_and_draw_cluster<'a>(
    cluster: &'a DagClusterLayout,
    node_w: usize,
    selected_id: Option<&str>,
    unicode: bool,
    theme: &TuiTheme,
) -> (Vec<PlacedNode<'a>>, DagCanvas) {
    let ranks = cluster.ranks.max(1);
    let mut layers: Vec<Vec<&DagNodeLayout>> = vec![Vec::new(); ranks];
    for n in &cluster.nodes {
        let r = n.rank.min(ranks - 1);
        layers[r].push(n);
    }
    for layer in &mut layers {
        layer.sort_by_key(|n| (n.order, n.agent.id.as_str()));
    }

    let gap_x = usize::from(DAG_NODE_GAP_X);
    let node_h = usize::from(DAG_NODE_H);
    let max_cols = layers.iter().map(Vec::len).max().unwrap_or(1);
    let content_w = max_cols
        .saturating_mul(node_w)
        .saturating_add(max_cols.saturating_sub(1).saturating_mul(gap_x));

    // Compute per-gap height so parallel routing buses stay readable.
    let mut gap_heights: Vec<usize> = vec![3; ranks.saturating_sub(1)];
    for (r, gap_h) in gap_heights.iter_mut().enumerate() {
        let crossing = cluster
            .edges
            .iter()
            .filter(|e| !e.is_back_edge)
            .filter(|e| {
                let sr = find_node_rank(cluster, &e.edge.from).unwrap_or(0);
                let tr = find_node_rank(cluster, &e.edge.to).unwrap_or(0);
                sr == r && tr > r
            })
            .count();
        if crossing >= 3 {
            *gap_h = 4;
        }
    }

    let mut rank_y = vec![0usize; ranks];
    for r in 1..ranks {
        rank_y[r] = rank_y[r - 1]
            .saturating_add(node_h)
            .saturating_add(gap_heights[r - 1]);
    }

    let back_edges: Vec<_> = cluster.edges.iter().filter(|e| e.is_back_edge).collect();
    let long_edges: Vec<_> = cluster
        .edges
        .iter()
        .filter(|e| {
            if e.is_back_edge {
                return false;
            }
            let sr = find_node_rank(cluster, &e.edge.from).unwrap_or(0);
            let tr = find_node_rank(cluster, &e.edge.to).unwrap_or(0);
            tr > sr + 1
        })
        .collect();

    let extra_gutter_w = long_edges.len().saturating_mul(3)
        + back_edges
            .len()
            .saturating_mul(if back_edges.is_empty() { 0 } else { 11 });
    let has_same_rank_back = back_edges
        .iter()
        .any(|e| find_node_rank(cluster, &e.edge.from) == find_node_rank(cluster, &e.edge.to));
    let total_w = content_w.saturating_add(extra_gutter_w).saturating_add(4);
    let total_h = rank_y[ranks - 1]
        .saturating_add(node_h)
        .saturating_add(if has_same_rank_back { 2 } else { 0 });

    let mut placed: Vec<PlacedNode<'a>> = Vec::with_capacity(cluster.nodes.len());
    let mut node_pos: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    for (r, layer) in layers.iter().enumerate() {
        let row_w = layer
            .len()
            .saturating_mul(node_w)
            .saturating_add(layer.len().saturating_sub(1).saturating_mul(gap_x));
        let x0 = (content_w.saturating_sub(row_w)) / 2;
        for (ord, node) in layer.iter().enumerate() {
            let x = x0.saturating_add(ord.saturating_mul(node_w + gap_x));
            let y = rank_y[r];
            node_pos.insert(node.agent.id.as_str(), (x, y, r));
            placed.push(PlacedNode {
                node,
                x,
                y,
                w: node_w,
                h: node_h,
            });
        }
    }

    let mut canvas = DagCanvas::new(total_w, total_h);
    for pn in &placed {
        canvas.mark_box(pn.x, pn.y, pn.w, pn.h);
    }

    let down_arrow = if unicode { "▼" } else { "v" };
    let up_arrow = if unicode { "▲" } else { "^" };
    let left_arrow = if unicode { "◀" } else { "<" };

    // Route standard forward edges (rank -> rank + 1).
    let mut bus_slot_by_gap: BTreeMap<usize, usize> = BTreeMap::new();
    for edge_layout in cluster.edges.iter().filter(|e| !e.is_back_edge) {
        let Some(&(sx, sy, sr)) = node_pos.get(edge_layout.edge.from.as_str()) else {
            continue;
        };
        let Some(&(tx, ty, tr)) = node_pos.get(edge_layout.edge.to.as_str()) else {
            continue;
        };
        if tr != sr + 1 {
            continue;
        }
        let highlighted =
            selected_id.is_some_and(|id| id == edge_layout.edge.from || id == edge_layout.edge.to);
        let style = edge_style(edge_layout.edge.kind, false, highlighted, theme);

        let src_cx = sx + node_w / 2;
        let dst_cx = tx + node_w / 2;
        let y_start = sy + node_h;
        let y_end = ty.saturating_sub(1);

        if src_cx == dst_cx {
            canvas.draw_vline(src_cx, y_start, y_end, style);
            canvas.draw_arrow(dst_cx, y_end, down_arrow, style);
            if y_end > y_start {
                let tag = edge_tag(&edge_layout.edge.kind, edge_layout.edge.pending_messages);
                canvas.try_write_label(src_cx + 1, y_start, &tag, style);
            }
        } else {
            let gap_h = gap_heights[sr];
            let slot = bus_slot_by_gap.entry(sr).or_insert(0);
            let bus_offset = if gap_h >= 4 { *slot % 2 } else { 0 };
            *slot += 1;
            let bus_y = (y_start + bus_offset).min(y_end.saturating_sub(1));

            canvas.draw_vline(src_cx, y_start, bus_y, style);
            canvas.draw_hline(src_cx, dst_cx, bus_y, style);
            canvas.draw_vline(dst_cx, bus_y, y_end, style);
            canvas.draw_arrow(dst_cx, y_end, down_arrow, style);

            let tag = edge_tag(&edge_layout.edge.kind, edge_layout.edge.pending_messages);
            let tag_w = UnicodeWidthStr::width(tag.as_str());
            let (lo, hi) = if src_cx <= dst_cx {
                (src_cx, dst_cx)
            } else {
                (dst_cx, src_cx)
            };
            if hi.saturating_sub(lo) > tag_w + 1 {
                let lx = lo + (hi - lo - tag_w) / 2;
                let ly = if bus_y + 1 < ty { bus_y + 1 } else { bus_y };
                canvas.try_write_label(lx, ly, &tag, style);
            }
        }
    }

    // Route long-span forward edges (tr > sr + 1) along dedicated right-side lanes.
    let mut lane_x = content_w.saturating_add(2);
    for edge_layout in &long_edges {
        let Some(&(sx, sy, _)) = node_pos.get(edge_layout.edge.from.as_str()) else {
            continue;
        };
        let Some(&(tx, ty, _)) = node_pos.get(edge_layout.edge.to.as_str()) else {
            continue;
        };
        let highlighted =
            selected_id.is_some_and(|id| id == edge_layout.edge.from || id == edge_layout.edge.to);
        let style = edge_style(edge_layout.edge.kind, false, highlighted, theme);
        let src_y = sy + node_h / 2;
        let dst_y = ty + node_h / 2;
        let gx = lane_x.min(total_w.saturating_sub(2));
        lane_x = lane_x.saturating_add(3);

        canvas.draw_hline(sx + node_w, gx, src_y, style);
        canvas.draw_vline(gx, src_y, dst_y, style);
        canvas.draw_hline(tx + node_w, gx, dst_y, style);
        canvas.draw_arrow(tx + node_w, dst_y, left_arrow, style);
    }

    // Route cycle back-edges via dedicated right gutter with [CYCLE] badge.
    for edge_layout in &back_edges {
        let Some(&(sx, sy, sr)) = node_pos.get(edge_layout.edge.from.as_str()) else {
            continue;
        };
        let Some(&(tx, ty, tr)) = node_pos.get(edge_layout.edge.to.as_str()) else {
            continue;
        };
        let highlighted =
            selected_id.is_some_and(|id| id == edge_layout.edge.from || id == edge_layout.edge.to);
        let style = edge_style(edge_layout.edge.kind, true, highlighted, theme);
        let src_right = sx + node_w;
        let dst_right = tx + node_w;

        if sr == tr {
            // Same-rank cycle loops below both nodes and enters target from beneath.
            let loop_y = (sy + node_h).min(total_h.saturating_sub(1));
            let gx = lane_x.min(total_w.saturating_sub(2));
            let dst_cx = tx + node_w / 2;
            canvas.draw_hline(src_right, gx, sy + node_h / 2, style);
            canvas.draw_vline(gx, sy + node_h / 2, loop_y, style);
            canvas.draw_hline(dst_cx, gx, loop_y, style);
            canvas.draw_arrow(dst_cx, loop_y, up_arrow, style);
            canvas.try_write_label(gx + 1, sy + node_h / 2, "[CYCLE]", style);
        } else {
            let src_y = sy + node_h / 2;
            let dst_y = ty + node_h / 2;
            let gx = lane_x.min(total_w.saturating_sub(2));
            canvas.draw_hline(src_right, gx, src_y, style);
            canvas.draw_vline(gx, dst_y, src_y, style);
            canvas.draw_hline(dst_right, gx, dst_y, style);
            canvas.draw_arrow(dst_right, dst_y, left_arrow, style);
            let mid_y = (src_y + dst_y) / 2;
            canvas.try_write_label(gx + 1, mid_y, "[CYCLE]", style);
        }
        lane_x = lane_x.saturating_add(11);
    }

    (placed, canvas)
}

fn render_drawer(
    state: &DashboardState,
    agent_id: &str,
    theme: &TuiTheme,
    rect: Rect,
    buf: &mut Buffer,
    hit_map: &mut DashboardHitMap,
) {
    if rect.width < 12 || rect.height < 5 {
        return;
    }
    let Some(agent) = state.find_agent(agent_id) else {
        return;
    };

    hit_map.drawer_rect = Some(rect);
    let bset = if state.unicode {
        rounded_border_set()
    } else {
        ascii_border_set()
    };
    let bg_style = theme.elevated_style();
    fill_rect(buf, rect, bg_style);
    draw_border_box(buf, rect, bset, theme.border_style(true));

    let ix = rect.x.saturating_add(1);
    let ir = rect.right().saturating_sub(1);
    let iw = usize::from(ir.saturating_sub(ix));
    if iw == 0 {
        return;
    }

    // Header row with close button [×].
    let mut y = rect.y.saturating_add(1);
    let close_label = if state.unicode { "[×]" } else { "[x]" };
    let close_w = UnicodeWidthStr::width(close_label) as u16;
    let close_x = ir.saturating_sub(close_w);
    write_span(
        buf,
        close_x,
        y,
        ir,
        close_label,
        theme.badge_style(BadgeKind::Action),
    );
    hit_map.drawer_close = Some(Rect::new(close_x, y, close_w, 1));

    let dot = status_glyph(agent.status, state.unicode);
    let hx = write_span(
        buf,
        ix,
        y,
        close_x.saturating_sub(1),
        dot,
        theme.status_style(status_tone(agent.status)),
    );
    let hx = write_span(buf, hx, y, close_x.saturating_sub(1), " ", bg_style);
    let title = truncate_end_width(
        &agent.label,
        usize::from(close_x.saturating_sub(hx + 1)),
        state.unicode,
    );
    write_span(
        buf,
        hx,
        y,
        close_x.saturating_sub(1),
        &title,
        bg_style.add_modifier(Modifier::BOLD),
    );
    y = y.saturating_add(1);

    // Reserve bottom rows for action buttons.
    let btn_rows = drawer_action_rows(iw);
    let content_bottom = rect.bottom().saturating_sub(1 + btn_rows);

    let write_line = |buf: &mut Buffer, row: u16, text: &str, style: Style| {
        if row < content_bottom {
            let clipped = truncate_end_width(text, iw, state.unicode);
            write_span(buf, ix, row, ir, &clipped, style);
        }
    };

    // Node details.
    write_line(
        buf,
        y,
        &format!(
            "id:{}  {}  {}",
            agent.id,
            agent.status.as_str(),
            kind_short(agent.kind)
        ),
        bg_style,
    );
    y = y.saturating_add(1);

    write_line(
        buf,
        y,
        &format!(
            "mode:{}  {}/{}",
            runtime_mode_str(agent.runtime_mode),
            agent.host,
            agent.worktree
        ),
        theme.dim_style(),
    );
    y = y.saturating_add(1);

    if !agent.summary.is_empty() && y < content_bottom {
        write_line(buf, y, &agent.summary, bg_style);
        y = y.saturating_add(1);
    }

    // Approval banner + stale_preview warning.
    let preview = state.previews.get(agent_id);
    let has_stale = preview
        .and_then(|p| p.pending_approval.as_ref())
        .is_some_and(|a| a.stale_preview);

    if let Some(ap) = preview.and_then(|p| p.pending_approval.as_ref())
        && y < content_bottom
    {
        if ap.stale_preview {
            let warn = format!(
                "{} STALE PREVIEW hash:{}",
                if state.unicode { "⚠" } else { "!" },
                short_hash(&ap.preview_hash)
            );
            write_line(buf, y, &warn, theme.badge_style(BadgeKind::Error));
        } else {
            let req = format!(
                "! APPROVAL {} hash:{}",
                ap.request_id,
                short_hash(&ap.preview_hash)
            );
            write_line(buf, y, &req, theme.badge_style(BadgeKind::Warn));
        }
        y = y.saturating_add(1);
        if !ap.prompt.is_empty() && y < content_bottom {
            write_line(buf, y, &format!("  {}", ap.prompt), bg_style);
            y = y.saturating_add(1);
        }
    }

    // Live tail / preview lines.
    if y < content_bottom {
        write_line(buf, y, "Live tail:", theme.dim_style());
        y = y.saturating_add(1);
    }
    let avail_tail = usize::from(content_bottom.saturating_sub(y));
    if avail_tail > 0 {
        match preview.filter(|p| !p.tail_lines.is_empty()) {
            Some(p) => {
                let start = p.tail_lines.len().saturating_sub(avail_tail);
                for line in &p.tail_lines[start..] {
                    write_line(buf, y, line, bg_style);
                    y = y.saturating_add(1);
                }
            }
            None => {
                write_line(buf, y, "(no tail yet - press p to Peek)", theme.dim_style());
            }
        }
    }

    // Action button bar.
    let mut bx = ix;
    let mut by = content_bottom;
    let max_by = rect.bottom().saturating_sub(1);
    for act in DrawerAction::ALL {
        let suffix = if act == DrawerAction::Approve && has_stale {
            "!"
        } else {
            ""
        };
        let label = format!("[{} {}{suffix}]", act.hotkey(), act.label());
        let lw = UnicodeWidthStr::width(label.as_str()) as u16;
        if bx > ix && bx.saturating_add(lw) > ir {
            bx = ix;
            by = by.saturating_add(1);
        }
        if by >= max_by {
            break;
        }
        let focused = state.focused_action == act;
        let style = if focused {
            theme.tab_style(true, false)
        } else if act == DrawerAction::Approve && has_stale {
            theme.badge_style(BadgeKind::Error)
        } else {
            theme.badge_style(BadgeKind::Action)
        };
        let end = write_span(buf, bx, by, ir, &label, style);
        hit_map.drawer_actions.push(DashboardHitBox {
            rect: Rect::new(bx, by, end.saturating_sub(bx), 1),
            target: DashboardHitTarget::DrawerAction(act),
        });
        bx = end.saturating_add(1);
    }
}

fn drawer_action_rows(inner_w: usize) -> u16 {
    let mut x = 0usize;
    let mut rows = 1u16;
    for act in DrawerAction::ALL {
        let lw = act.label().len() + 5;
        if x > 0 && x + lw > inner_w {
            rows += 1;
            x = lw + 1;
        } else {
            x += lw + 1;
        }
    }
    rows
}

const fn node_matches_filter(node: &AgentNodeDto, filter: DashboardFilter) -> bool {
    match filter {
        DashboardFilter::All | DashboardFilter::Linked | DashboardFilter::Standalone => true,
        DashboardFilter::Running => matches!(node.status, AgentStatus::Running),
        DashboardFilter::Attention => {
            node.attention > 0
                || matches!(
                    node.status,
                    AgentStatus::WaitingApproval | AgentStatus::Red | AgentStatus::Disconnected
                )
        }
    }
}

const fn filter_label(filter: DashboardFilter) -> &'static str {
    match filter {
        DashboardFilter::All => "All",
        DashboardFilter::Running => "Running",
        DashboardFilter::Attention => "Attention",
        DashboardFilter::Linked => "Linked",
        DashboardFilter::Standalone => "Standalone",
    }
}

const fn status_tone(status: AgentStatus) -> StatusTone {
    match status {
        AgentStatus::Running => StatusTone::Running,
        AgentStatus::Idle => StatusTone::Idle,
        AgentStatus::WaitingApproval => StatusTone::WaitingApproval,
        AgentStatus::Green => StatusTone::Ok,
        AgentStatus::Red => StatusTone::Error,
        AgentStatus::Disconnected => StatusTone::Disconnected,
    }
}

const fn status_glyph(status: AgentStatus, unicode: bool) -> &'static str {
    if !unicode {
        return match status {
            AgentStatus::Running => "*",
            AgentStatus::Idle => "o",
            AgentStatus::WaitingApproval => "!",
            AgentStatus::Green => "+",
            AgentStatus::Red => "x",
            AgentStatus::Disconnected => ".",
        };
    }
    match status {
        AgentStatus::Running => "●",
        AgentStatus::Idle => "○",
        AgentStatus::WaitingApproval => "▲",
        AgentStatus::Green => "◆",
        AgentStatus::Red => "✕",
        AgentStatus::Disconnected => "◌",
    }
}

const fn kind_short(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::ZenpiHeadless => "zenpi",
        AgentKind::ZentermJob => "job",
        AgentKind::Claude => "claude",
        AgentKind::Codex => "codex",
        AgentKind::Shell => "shell",
    }
}

const fn runtime_mode_str(mode: AgentRuntimeMode) -> &'static str {
    match mode {
        AgentRuntimeMode::Headless => "headless",
        AgentRuntimeMode::AttachedPty => "attached_pty",
        AgentRuntimeMode::RemoteSsh => "remote_ssh",
    }
}

fn format_phase(phase: ConnectionPhase) -> String {
    match phase {
        ConnectionPhase::Connected => "connected".to_owned(),
        ConnectionPhase::Connecting => "connecting".to_owned(),
        ConnectionPhase::Handshaking => "handshaking".to_owned(),
        ConnectionPhase::HostKeyPrompt => "host_key".to_owned(),
        ConnectionPhase::Reconnecting {
            attempt,
            next_retry_ms,
        } => {
            let secs = next_retry_ms.div_ceil(1000);
            format!("retry#{attempt} {secs}s")
        }
        ConnectionPhase::Disconnected => "disconnected".to_owned(),
        ConnectionPhase::Failed => "failed".to_owned(),
    }
}

fn format_telemetry(telemetry: Option<DashboardTelemetry>) -> String {
    let Some(t) = telemetry else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(mib) = t.rss_mib {
        parts.push(format!("rss:{mib:.1}MiB"));
    }
    if let Some(tok) = t.tokens {
        let s = if tok >= 1_000_000 {
            format!("tok:{:.1}M", tok as f64 / 1_000_000.0)
        } else if tok >= 1_000 {
            format!("tok:{:.1}k", tok as f64 / 1_000.0)
        } else {
            format!("tok:{tok}")
        };
        parts.push(s);
    }
    parts.join(" ")
}

fn edge_style(
    kind: AgentEdgeKind,
    is_back_edge: bool,
    highlighted: bool,
    theme: &TuiTheme,
) -> Style {
    if is_back_edge {
        let mut s = theme.warn_style();
        if highlighted {
            s = s.add_modifier(Modifier::BOLD);
        }
        return s;
    }
    let idx = match kind {
        AgentEdgeKind::WorktreeOf => 0,
        AgentEdgeKind::Spawn => 1,
        AgentEdgeKind::DependsOn => 2,
        AgentEdgeKind::SharedGoal => 3,
        AgentEdgeKind::Handoff => 4,
    };
    let mut s = Style::default().fg(theme.accent_color(idx));
    if highlighted {
        s = s.add_modifier(Modifier::BOLD);
    }
    s
}

fn edge_tag(kind: &AgentEdgeKind, pending_messages: u32) -> String {
    if pending_messages > 0 {
        format!("{}·{pending_messages}m", kind.as_str())
    } else {
        kind.as_str().to_owned()
    }
}

fn short_hash(hash: &str) -> &str {
    if hash.len() <= 10 { hash } else { &hash[..10] }
}

fn mask_to_glyph(mask: u8, unicode: bool) -> &'static str {
    if !unicode {
        return match mask {
            0 => " ",
            m if m == BIT_UP || m == BIT_DOWN || m == (BIT_UP | BIT_DOWN) => "|",
            m if m == BIT_LEFT || m == BIT_RIGHT || m == (BIT_LEFT | BIT_RIGHT) => "-",
            _ => "+",
        };
    }
    match mask {
        0 => " ",
        m if m == BIT_UP || m == BIT_DOWN || m == (BIT_UP | BIT_DOWN) => "│",
        m if m == BIT_LEFT || m == BIT_RIGHT || m == (BIT_LEFT | BIT_RIGHT) => "─",
        m if m == (BIT_DOWN | BIT_RIGHT) => "╭",
        m if m == (BIT_DOWN | BIT_LEFT) => "╮",
        m if m == (BIT_UP | BIT_RIGHT) => "╰",
        m if m == (BIT_UP | BIT_LEFT) => "╯",
        m if m == (BIT_UP | BIT_DOWN | BIT_RIGHT) => "├",
        m if m == (BIT_UP | BIT_DOWN | BIT_LEFT) => "┤",
        m if m == (BIT_LEFT | BIT_RIGHT | BIT_DOWN) => "┬",
        m if m == (BIT_LEFT | BIT_RIGHT | BIT_UP) => "┴",
        _ => "┼",
    }
}

fn find_node_rank(cluster: &DagClusterLayout, id: &str) -> Option<usize> {
    cluster
        .nodes
        .iter()
        .find(|n| n.agent.id == id)
        .map(|n| n.rank)
}

fn grid_columns(width: u16, count: usize) -> usize {
    let min_w = 24u16;
    let gap = 1u16;
    let fit = usize::from((width.saturating_add(gap)) / (min_w + gap)).max(1);
    fit.min(count.max(1))
}

const fn card_height_for(section_h: u16) -> u16 {
    if section_h >= 6 { 5 } else { 4 }
}

const fn contains_point(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn add_signed_clamped(base: u16, delta: i32, max: u16) -> u16 {
    let next = (i32::from(base) + delta).clamp(0, i32::from(max));
    next as u16
}

fn slice_cols(text: &str, start_col: usize, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let mut col = 0usize;
    let mut used = 0usize;
    let mut out = String::new();
    for g in text.graphemes(true) {
        let gw = UnicodeWidthStr::width(g);
        if col + gw <= start_col {
            col += gw;
            continue;
        }
        if col < start_col {
            col += gw;
            continue;
        }
        if used + gw > max_cols {
            break;
        }
        out.push_str(g);
        col += gw;
        used += gw;
    }
    out
}

fn draw_border_box(
    buf: &mut Buffer,
    rect: Rect,
    bset: ratatui::symbols::border::Set<'static>,
    style: Style,
) {
    let right = rect.right().saturating_sub(1);
    let bottom = rect.bottom().saturating_sub(1);
    for x in rect.x.saturating_add(1)..right {
        set_cell(buf, x, rect.y, bset.horizontal_top, style);
        set_cell(buf, x, bottom, bset.horizontal_bottom, style);
    }
    for y in rect.y.saturating_add(1)..bottom {
        set_cell(buf, rect.x, y, bset.vertical_left, style);
        set_cell(buf, right, y, bset.vertical_right, style);
    }
    set_cell(buf, rect.x, rect.y, bset.top_left, style);
    set_cell(buf, right, rect.y, bset.top_right, style);
    set_cell(buf, rect.x, bottom, bset.bottom_left, style);
    set_cell(buf, right, bottom, bset.bottom_right, style);
}

fn fill_row(buf: &mut Buffer, x: u16, y: u16, width: u16, style: Style) {
    fill_rect(buf, Rect::new(x, y, width, 1), style);
}

fn fill_rect(buf: &mut Buffer, area: Rect, style: Style) {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(" ");
                cell.set_style(style);
            }
        }
    }
}

fn set_cell(buf: &mut Buffer, x: u16, y: u16, symbol: &str, style: Style) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(symbol);
        cell.set_style(style);
    }
}

fn write_span(buf: &mut Buffer, mut x: u16, y: u16, right: u16, text: &str, style: Style) -> u16 {
    for g in text.graphemes(true) {
        let gw = UnicodeWidthStr::width(g);
        if gw == 0 {
            continue;
        }
        if x.saturating_add(gw as u16) > right {
            break;
        }
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_symbol(g);
            cell.set_style(style);
        }
        for pad in 1..gw {
            if let Some(cell) = buf.cell_mut((x + pad as u16, y)) {
                cell.set_symbol("");
                cell.set_style(style);
            }
        }
        x = x.saturating_add(gw as u16);
    }
    x
}

fn write_centered_dim(buf: &mut Buffer, area: Rect, text: &str, theme: &TuiTheme, unicode: bool) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let clipped = truncate_end_width(text, usize::from(area.width), unicode);
    let w = UnicodeWidthStr::width(clipped.as_str()) as u16;
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height / 2;
    write_span(buf, x, y, area.right(), &clipped, theme.dim_style());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synergy::agent_graph::{AGENT_GRAPH_SCHEMA_VERSION, AgentEdgeDto};
    use crate::synergy::tokens::ThemeMode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::BTreeSet;

    fn node(id: &str, label: &str, status: AgentStatus, summary: &str) -> AgentNodeDto {
        AgentNodeDto {
            id: id.to_owned(),
            label: label.to_owned(),
            kind: AgentKind::ZenpiHeadless,
            runtime_mode: AgentRuntimeMode::Headless,
            host: "local".to_owned(),
            cwd: "/repo".to_owned(),
            worktree: "main".to_owned(),
            status,
            summary: summary.to_owned(),
            attention: u32::from(matches!(
                status,
                AgentStatus::WaitingApproval | AgentStatus::Red
            )),
            heartbeat_ms: 1_000,
            session_ref: Some(format!("sess-{id}")),
            block_id: None,
        }
    }

    fn edge(from: &str, to: &str, kind: AgentEdgeKind, pending: u32) -> AgentEdgeDto {
        AgentEdgeDto {
            from: from.to_owned(),
            to: to.to_owned(),
            kind,
            label: String::new(),
            pending_messages: pending,
        }
    }

    fn snap(agents: Vec<AgentNodeDto>, edges: Vec<AgentEdgeDto>) -> AgentGraphSnapshot {
        AgentGraphSnapshot {
            schema_version: AGENT_GRAPH_SCHEMA_VERSION,
            project_root: "/repo".to_owned(),
            generated_ms: 42,
            agents,
            edges,
        }
    }

    fn draw_buf(
        state: &DashboardState,
        theme: &TuiTheme,
        w: u16,
        h: u16,
    ) -> (Buffer, DashboardHitMap) {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).expect("test backend");
        let mut hit_map = DashboardHitMap::default();
        terminal
            .draw(|f| {
                f.render_stateful_widget(
                    DashboardWidget::new(state, theme),
                    f.area(),
                    &mut hit_map,
                );
            })
            .expect("draw");
        (terminal.backend().buffer().clone(), hit_map)
    }

    fn buf_text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0u16;
            while x < buf.area.width {
                if let Some(c) = buf.cell((x, y)) {
                    let s = c.symbol();
                    let w = UnicodeWidthStr::width(s);
                    if !s.is_empty() {
                        out.push_str(s);
                    }
                    x = x.saturating_add(w.max(1) as u16);
                } else {
                    x = x.saturating_add(1);
                }
            }
            out.push('\n');
        }
        out
    }

    fn mixed_state() -> DashboardState {
        let agents = vec![
            node("solo-1", "lint-bot", AgentStatus::Running, "clippy pass"),
            node(
                "solo-2",
                "audit-bot",
                AgentStatus::WaitingApproval,
                "rm -rf?",
            ),
            node("orch", "orchestrator", AgentStatus::Running, "fanout"),
            node("w-a", "worker-a", AgentStatus::Green, "done"),
            node("w-b", "worker-b", AgentStatus::Red, "gate failed"),
            node("rev", "reviewer", AgentStatus::Disconnected, "offline"),
        ];
        let edges = vec![
            edge("orch", "w-a", AgentEdgeKind::Spawn, 0),
            edge("orch", "w-b", AgentEdgeKind::WorktreeOf, 0),
            edge("w-a", "rev", AgentEdgeKind::DependsOn, 0),
            edge("w-b", "rev", AgentEdgeKind::Handoff, 2),
        ];
        DashboardState::new(snap(agents, edges))
            .with_telemetry(DashboardTelemetry::new(Some(42.5), Some(128_400)))
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn click(col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn isolated_only_renders_equal_height_bento_cards() {
        let state = DashboardState::new(snap(
            vec![
                node("a", "alpha", AgentStatus::Running, "indexing"),
                node("b", "beta", AgentStatus::WaitingApproval, "approve edit"),
                node("c", "gamma", AgentStatus::Green, "verified"),
            ],
            vec![],
        ));
        let theme = TuiTheme::default();
        let (buf, hits) = draw_buf(&state, &theme, 100, 24);
        let text = buf_text(&buf);
        assert!(text.contains("Standalone Agents (3)"));
        assert!(!text.contains("DAG ("));
        assert!(text.contains("╭") && text.contains("╰"));
        assert!(text.contains("!1"));
        assert_eq!(hits.cards.len(), 3);
        let heights: BTreeSet<u16> = hits.cards.iter().map(|c| c.rect.height).collect();
        assert_eq!(heights.len(), 1, "cards must have equal height");
    }

    #[test]
    fn dag_only_renders_sugiyama_layers_and_orthogonal_arrows() {
        let agents = vec![
            node("r0", "root", AgentStatus::Running, "plan"),
            node("r1a", "left", AgentStatus::Green, "ok"),
            node("r1b", "right", AgentStatus::Running, "build"),
            node("r2", "sink", AgentStatus::Idle, "merge"),
        ];
        let edges = vec![
            edge("r0", "r1a", AgentEdgeKind::Spawn, 0),
            edge("r0", "r1b", AgentEdgeKind::WorktreeOf, 0),
            edge("r1a", "r2", AgentEdgeKind::DependsOn, 0),
            edge("r1b", "r2", AgentEdgeKind::Handoff, 3),
            edge("r0", "r2", AgentEdgeKind::SharedGoal, 0),
        ];
        let state = DashboardState::new(snap(agents, edges));
        let theme = TuiTheme::default();
        let (buf, hits) = draw_buf(&state, &theme, 140, 40);
        let text = buf_text(&buf);
        assert!(!text.contains("Standalone Agents"));
        assert!(text.contains("DAG (1)"));
        assert!(text.contains("spawn"));
        assert!(text.contains("depends_on"));
        assert!(text.contains("handoff"));
        assert!(text.contains("worktree_of"));
        assert!(text.contains("shared_goal"));
        assert!(text.contains("▼"));
        assert!(text.contains("handoff·3m") || text.contains("3m"));
        let r0_y = hits.rect_for_agent("r0").expect("r0").y;
        let r1a_y = hits.rect_for_agent("r1a").expect("r1a").y;
        let r2_y = hits.rect_for_agent("r2").expect("r2").y;
        assert!(r0_y < r1a_y && r1a_y < r2_y, "Sugiyama ranks must descend");
    }

    #[test]
    fn mixed_isolated_and_dag_partitions_and_shows_telemetry() {
        let state = mixed_state();
        let theme = TuiTheme::default();
        let summary = state.summary();
        assert_eq!(summary.total, 6);
        assert_eq!(summary.running, 2);
        assert_eq!(summary.waiting_approval, 1);
        assert_eq!(summary.red, 1);
        assert_eq!(summary.disconnected, 1);
        assert_eq!(summary.cards, 2);
        assert_eq!(summary.dag_clusters, 1);

        let (buf, hits) = draw_buf(&state, &theme, 140, 40);
        let text = buf_text(&buf);
        assert!(text.contains("total:6"));
        assert!(text.contains("run:2"));
        assert!(text.contains("wait:1"));
        assert!(text.contains("red:1"));
        assert!(text.contains("disc:1"));
        assert!(text.contains("cards:2"));
        assert!(text.contains("dag:1"));
        assert!(text.contains("rss:42.5MiB"));
        assert!(text.contains("tok:128.4k"));
        assert_eq!(hits.cards.len(), 2);
        assert_eq!(hits.dag_nodes.len(), 4);
    }

    #[test]
    fn cycle_back_edge_renders_cycle_marker_and_return_arrow() {
        let state = DashboardState::new(snap(
            vec![
                node("a", "planner", AgentStatus::Running, "loop"),
                node("b", "critic", AgentStatus::Running, "review"),
            ],
            vec![
                edge("a", "b", AgentEdgeKind::Handoff, 1),
                edge("b", "a", AgentEdgeKind::DependsOn, 0),
            ],
        ));
        let theme = TuiTheme::default();
        let (buf, _) = draw_buf(&state, &theme, 120, 30);
        let text = buf_text(&buf);
        assert!(text.contains("[CYCLE]"));
        assert!(text.contains("◀") || text.contains("▲"));
    }

    #[test]
    fn disconnected_remote_host_banner_and_reconnect_click() {
        let hosts = vec![
            RemoteHostSummary {
                id: "h-ok".to_owned(),
                alias: "prod-ok".to_owned(),
                host: "10.0.0.1".to_owned(),
                port: 22,
                user: "ops".to_owned(),
                phase: ConnectionPhase::Connected,
                latency_ms: Some(12),
                active_sessions: 1,
                last_error: None,
            },
            RemoteHostSummary {
                id: "h-gpu".to_owned(),
                alias: "gpu-01".to_owned(),
                host: "10.0.0.2".to_owned(),
                port: 22,
                user: "ops".to_owned(),
                phase: ConnectionPhase::Reconnecting {
                    attempt: 2,
                    next_retry_ms: 4_000,
                },
                latency_ms: None,
                active_sessions: 3,
                last_error: Some("reset".to_owned()),
            },
            RemoteHostSummary {
                id: "h-fail".to_owned(),
                alias: "build-02".to_owned(),
                host: "10.0.0.3".to_owned(),
                port: 22,
                user: "ops".to_owned(),
                phase: ConnectionPhase::Failed,
                latency_ms: None,
                active_sessions: 0,
                last_error: Some("auth".to_owned()),
            },
        ];
        let mut state = mixed_state().with_remote_hosts(hosts);
        assert_eq!(state.summary().remote_disconnected, 2);
        let theme = TuiTheme::default();
        let (buf, hits) = draw_buf(&state, &theme, 120, 30);
        let text = buf_text(&buf);
        assert!(!text.contains("prod-ok"));
        assert!(text.contains("gpu-01"));
        assert!(text.contains("retry#2 4s"));
        assert!(text.contains("build-02"));

        let badge = hits.rect_for_host_badge("h-gpu").expect("gpu badge");
        assert_eq!(
            state.handle_mouse(click(badge.x, badge.y), &hits),
            DashboardAction::ReconnectHost {
                host_id: "h-gpu".to_owned()
            }
        );
    }

    #[test]
    fn filter_chips_keyboard_and_mouse_filter_views() {
        let mut state = mixed_state();
        let theme = TuiTheme::default();
        let (_, hits) = draw_buf(&state, &theme, 140, 40);

        let linked = hits
            .rect_for_chip(DashboardFilter::Linked)
            .expect("linked chip");
        assert_eq!(
            state.handle_mouse(click(linked.x, linked.y), &hits),
            DashboardAction::FilterChanged(DashboardFilter::Linked)
        );
        assert!(state.visible_cards().is_empty());
        assert_eq!(state.visible_clusters().len(), 1);

        assert_eq!(
            state.handle_key(key(KeyCode::Char('5'))),
            DashboardAction::FilterChanged(DashboardFilter::Standalone)
        );
        assert_eq!(state.visible_cards().len(), 2);
        assert!(state.visible_clusters().is_empty());

        assert_eq!(
            state.handle_key(key(KeyCode::Char('3'))),
            DashboardAction::FilterChanged(DashboardFilter::Attention)
        );
        assert_eq!(state.visible_cards().len(), 1);
        assert_eq!(state.visible_clusters().len(), 1);

        assert_eq!(
            state.handle_key(key(KeyCode::Char('2'))),
            DashboardAction::FilterChanged(DashboardFilter::Running)
        );
        assert_eq!(state.visible_cards().len(), 1);
        assert_eq!(state.visible_clusters().len(), 1);

        assert_eq!(
            state.handle_key(key(KeyCode::Char('1'))),
            DashboardAction::FilterChanged(DashboardFilter::All)
        );
    }

    #[test]
    fn selection_navigation_mouse_click_and_pan_scroll() {
        let mut state = mixed_state();
        let theme = TuiTheme::default();
        let initial = state.selected_agent().expect("initial").to_owned();
        assert_eq!(initial, "solo-2");

        let act = state.handle_key(key(KeyCode::Tab));
        assert!(matches!(act, DashboardAction::SelectionChanged(ref id) if id != &initial));
        let (_, hits) = draw_buf(&state, &theme, 140, 40);

        let target_rect = hits.rect_for_agent("w-b").expect("w-b rect");
        assert_eq!(
            state.handle_mouse(click(target_rect.x + 1, target_rect.y + 1), &hits),
            DashboardAction::SelectionChanged("w-b".to_owned())
        );
        assert_eq!(
            state.handle_mouse(click(target_rect.x + 1, target_rect.y + 1), &hits),
            DashboardAction::DrawerOpened("w-b".to_owned())
        );
        assert!(state.drawer_open());
        assert_eq!(
            state.handle_key(key(KeyCode::Esc)),
            DashboardAction::DrawerClosed
        );

        state.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        state.handle_key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT));
        assert_eq!(state.scroll_offset(), (4, 2));

        let vp = hits.dag_viewport.expect("dag viewport");
        state.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: vp.x + 1,
                row: vp.y + 1,
                modifiers: KeyModifiers::NONE,
            },
            &hits,
        );
        assert_eq!(state.scroll_offset(), (4, 4));
        state.handle_key(key(KeyCode::Home));
        assert_eq!(state.scroll_offset(), (0, 0));
    }

    #[test]
    fn peek_action_drawer_stale_preview_and_all_actions() {
        let mut state = mixed_state().with_preview(
            "solo-2",
            AgentPreview::default()
                .with_tail(["step 1: scan", "step 2: waiting approval"])
                .with_approval(PendingApproval::new(
                    "req-9",
                    "abcdef1234567890",
                    "Delete temp cache?",
                    true,
                )),
        );
        assert_eq!(state.selected_agent(), Some("solo-2"));
        assert_eq!(
            state.handle_key(key(KeyCode::Enter)),
            DashboardAction::DrawerOpened("solo-2".to_owned())
        );
        let theme = TuiTheme::default();
        let (buf, hits) = draw_buf(&state, &theme, 140, 40);
        let text = buf_text(&buf);
        assert!(text.contains("STALE PREVIEW"));
        assert!(text.contains("abcdef1234"));
        assert!(text.contains("Delete temp cache?"));
        assert!(text.contains("step 2: waiting approval"));

        assert_eq!(
            state.handle_key(key(KeyCode::Char('p'))),
            DashboardAction::Peek {
                agent_id: "solo-2".to_owned()
            }
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('a'))),
            DashboardAction::Attach {
                agent_id: "solo-2".to_owned(),
                session_ref: Some("sess-solo-2".to_owned()),
            }
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('y'))),
            DashboardAction::Approve {
                agent_id: "solo-2".to_owned(),
                request_id: Some("req-9".to_owned()),
                preview_hash: Some("abcdef1234567890".to_owned()),
                stale_preview: true,
            }
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('n'))),
            DashboardAction::Deny {
                agent_id: "solo-2".to_owned(),
                request_id: Some("req-9".to_owned()),
                preview_hash: Some("abcdef1234567890".to_owned()),
            }
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('s'))),
            DashboardAction::Steer {
                agent_id: "solo-2".to_owned()
            }
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('r'))),
            DashboardAction::Retry {
                agent_id: "solo-2".to_owned()
            }
        );
        let cancel_btn = hits
            .rect_for_drawer_action(DrawerAction::Cancel)
            .expect("cancel btn");
        assert_eq!(
            state.handle_mouse(click(cancel_btn.x, cancel_btn.y), &hits),
            DashboardAction::Cancel {
                agent_id: "solo-2".to_owned()
            }
        );
        let close_btn = hits.drawer_close.expect("close btn");
        assert_eq!(
            state.handle_mouse(click(close_btn.x, close_btn.y), &hits),
            DashboardAction::DrawerClosed
        );
    }

    #[test]
    fn cjk_width_handling_preserves_borders() {
        let mut a = node(
            "zh1",
            "架构评审代理节点",
            AgentStatus::Running,
            "正在检查中文宽度与截断",
        );
        a.host = "东京节点".to_owned();
        let state = DashboardState::new(snap(vec![a], vec![])).with_preview(
            "zh1",
            AgentPreview::default().with_approval(PendingApproval::new(
                "r-zh",
                "1234567890",
                "允许修改生产配置？",
                false,
            )),
        );
        let mut opened = state.clone();
        opened.open_drawer();
        let theme = TuiTheme::default();
        let (buf, hits) = draw_buf(&opened, &theme, 80, 24);
        let card = hits.rect_for_agent("zh1").expect("zh card");
        let right_sym = buf
            .cell((card.right() - 1, card.y + 1))
            .expect("border")
            .symbol();
        assert_eq!(right_sym, "┃");
        let text = buf_text(&buf);
        assert!(text.contains("允许修改"), "drawer output:\n{text}");
    }

    #[test]
    fn dark_light_mono_and_ascii_modes() {
        let state = mixed_state();
        let dark = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let light = TuiTheme::new(ThemeMode::Light, ColorDepth::TrueColor);
        let mono = TuiTheme::new(ThemeMode::Dark, ColorDepth::Mono);

        let (b_dark, _) = draw_buf(&state, &dark, 120, 30);
        let (b_light, _) = draw_buf(&state, &light, 120, 30);
        assert_ne!(
            b_dark.cell((0, 0)).expect("c").bg,
            b_light.cell((0, 0)).expect("c").bg
        );

        let (b_mono, _) = draw_buf(&state, &mono, 120, 30);
        assert_eq!(
            b_mono.cell((0, 5)).expect("c").fg,
            mono.resolve_color(mono.tokens().text)
        );

        let ascii = state.with_unicode(false);
        let (b_ascii, _) = draw_buf(&ascii, &dark, 140, 40);
        let text = buf_text(&b_ascii);
        assert!(text.contains("+") && text.contains("-->"));
        for ch in ['╭', '╮', '╰', '╯', '┏', '┓', '┗', '┛', '▼', '◀', '●'] {
            assert!(!text.contains(ch), "unexpected unicode glyph {ch}");
        }
    }

    #[test]
    fn viewport_matrix_80x24_140x40_220x60() {
        let theme = TuiTheme::default();
        for (w, h) in [(80, 24), (140, 40), (220, 60)] {
            let mut state = mixed_state();
            let (b_closed, hits_closed) = draw_buf(&state, &theme, w, h);
            assert_eq!(b_closed.area.width, w);
            assert_eq!(b_closed.area.height, h);
            assert!(!hits_closed.cards.is_empty());

            state.open_drawer();
            let (b_open, hits_open) = draw_buf(&state, &theme, w, h);
            assert_eq!(b_open.area.width, w);
            assert!(hits_open.drawer_rect.is_some());
            assert_eq!(hits_open.drawer_actions.len(), DrawerAction::ALL.len());
        }
    }

    #[test]
    fn layout_spec_roundtrip_and_set_snapshot_preserves_selection() {
        let mut state = mixed_state();
        state.select_agent("w-a");
        state.set_filter(DashboardFilter::Linked);
        let spec = state.to_layout_spec();
        assert_eq!(spec.filter, DashboardFilter::Linked);
        assert_eq!(spec.selected_agent.as_deref(), Some("w-a"));

        let mut restored = mixed_state();
        restored.apply_layout_spec(&spec);
        assert_eq!(restored.filter(), DashboardFilter::Linked);
        assert_eq!(restored.selected_agent(), Some("w-a"));

        // Preserves valid selection across refresh, falls back when removed.
        restored.set_snapshot(snap(
            vec![
                node("w-a", "worker-a", AgentStatus::Running, "ok"),
                node("w-c", "worker-c", AgentStatus::Idle, "new"),
            ],
            vec![edge("w-a", "w-c", AgentEdgeKind::Spawn, 0)],
        ));
        assert_eq!(restored.selected_agent(), Some("w-a"));

        restored.set_snapshot(snap(
            vec![node("only", "solo", AgentStatus::Idle, "done")],
            vec![],
        ));
        // Under Linked filter an isolated node is hidden.
        assert_eq!(restored.selected_agent(), None);
        restored.set_filter(DashboardFilter::All);
        assert_eq!(restored.selected_agent(), Some("only"));
    }
}
