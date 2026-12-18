//! Shared `BentoLayoutSpec` v1 schema and pure Freeform split-tree engine.
//!
//! Mirrors `zenterm-layout` semantics (`Add`, `Close`, `Place`, `Balance`,
//! `AddRoot`, `TileGrid`, `Optimize`, divider drag with `k/n` snap, `Magnify`,
//! ephemeral overlay) and provides zero-restart mode switching between
//! `Freeform`, `Preset`, and `Dashboard`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Shared `BentoLayoutSpec` schema version.
pub const BENTO_SCHEMA_VERSION: u32 = 1;
/// Maximum serialized byte size accepted for a `BentoLayoutSpec`.
pub const MAX_BENTO_SPEC_BYTES: usize = 256 * 1024;
/// Maximum total nodes allowed in a Freeform split tree.
pub const MAX_FREEFORM_NODES: usize = 512;
/// Maximum tree depth allowed in a Freeform split tree.
pub const MAX_FREEFORM_DEPTH: usize = 64;
/// Maximum collapsed entries allowed in a preset spec.
pub const MAX_COLLAPSED_SLOTS: usize = 64;
/// Maximum slot bindings allowed in a preset spec.
pub const MAX_SLOT_BINDINGS: usize = 128;
/// Maximum pane count accepted by [`optimize_grid_dims`].
pub const MAX_GRID_BLOCKS: usize = 256;

/// Identifier of a split node inside a [`FreeformLayout`].
pub type NodeId = u64;

/// Minimum share of a split's first child.
pub const MIN_RATIO: f32 = 0.1;
/// Maximum share of a split's first child.
pub const MAX_RATIO: f32 = 0.9;
/// Columns filled by [`FreeformLayout::place`] before stacking rows.
pub const PLACE_MAX_COLUMNS: usize = 5;
/// Centered scale of the ephemeral overlay rectangle.
pub const EPHEMERAL_SCALE: f32 = 0.7;

/// Minimum allowed percentage for any preset column ratio.
pub const PRESET_RATIO_MIN: u16 = 5;
/// Maximum allowed percentage for any preset column ratio.
pub const PRESET_RATIO_MAX: u16 = 90;
/// Required sum of preset column ratios.
pub const PRESET_RATIO_TOTAL: u16 = 100;

/// Errors returned by `BentoLayoutSpec` validation and Freeform operations.
#[derive(Clone, Debug, PartialEq, Error)]
pub enum BentoError {
    #[error("unsupported bento schema version {found} (expected {expected})")]
    SchemaVersion { found: u32, expected: u32 },
    #[error("bento spec exceeds maximum size of {max} bytes (got {found})")]
    SpecTooLarge { found: usize, max: usize },
    #[error("invalid split ratio {0}")]
    InvalidRatio(f32),
    #[error("invalid preset ratios ({left}, {center}, {right})")]
    InvalidPresetRatios { left: u16, center: u16, right: u16 },
    #[error("invalid row weights (gantt={gantt}, execution={execution})")]
    InvalidRowWeights { gantt: u16, execution: u16 },
    #[error("unknown slot `{0}`")]
    UnknownSlot(String),
    #[error("duplicate slot `{0}`")]
    DuplicateSlot(String),
    #[error("empty slot id")]
    EmptySlotId,
    #[error("unknown split node {0}")]
    UnknownNode(NodeId),
    #[error("cannot remove last slot `{0}`")]
    LastSlot(String),
    #[error("no ephemeral slot")]
    NoEphemeral,
    #[error("tree depth exceeds maximum {0}")]
    MaxDepthExceeded(usize),
    #[error("tree node count exceeds maximum {0}")]
    MaxNodesExceeded(usize),
    #[error("invalid bento layout: {0}")]
    Invalid(String),
    #[error("bento JSON: {0}")]
    Json(String),
}

/// Active view mode for a Layer-2 page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PageViewMode {
    #[default]
    Freeform,
    Preset,
    Dashboard,
}

/// Named responsive 3-column bento presets shared with `src/layout.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetKind {
    Project,
    Goal,
    Learn,
    Review,
    Session,
}

impl PresetKind {
    pub const ALL: [Self; 5] = [
        Self::Project,
        Self::Goal,
        Self::Learn,
        Self::Review,
        Self::Session,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Goal => "goal",
            Self::Learn => "learn",
            Self::Review => "review",
            Self::Session => "session",
        }
    }
}

/// Canonical named slot IDs for each preset, matching `zenterm-layout`.
pub const fn preset_slots(kind: PresetKind) -> &'static [&'static str] {
    match kind {
        PresetKind::Project => &[
            "project_conversation",
            "resources",
            "arch",
            "gantt",
            "execution",
            "browser",
            "terminal",
        ],
        PresetKind::Goal => &[
            "goal_conversation",
            "resources",
            "project_conversation",
            "arch",
            "gantt",
            "execution",
            "event_timeline",
            "browser",
            "terminal",
        ],
        PresetKind::Learn => &[
            "learn_conversation",
            "learn_resources",
            "learn_queue",
            "learn_mapping",
            "evidence",
            "browser",
            "terminal",
        ],
        PresetKind::Review => &[
            "review_conversation",
            "checks",
            "approval_queue",
            "diff",
            "terminal",
            "browser",
        ],
        PresetKind::Session => &[
            "session_list",
            "session_conversation",
            "replay_controls",
            "event_timeline",
            "gantt",
            "browser",
            "terminal",
        ],
    }
}

/// Left/center/right column percentage ratios for a preset page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetRatios {
    pub left: u16,
    pub center: u16,
    pub right: u16,
}

impl Default for PresetRatios {
    fn default() -> Self {
        Self {
            left: 30,
            center: 45,
            right: 25,
        }
    }
}

impl PresetRatios {
    pub fn validate(self) -> Result<(), BentoError> {
        let sum = self
            .left
            .saturating_add(self.center)
            .saturating_add(self.right);
        if !(PRESET_RATIO_MIN..=PRESET_RATIO_MAX).contains(&self.left)
            || !(PRESET_RATIO_MIN..=PRESET_RATIO_MAX).contains(&self.center)
            || !(PRESET_RATIO_MIN..=PRESET_RATIO_MAX).contains(&self.right)
            || sum != PRESET_RATIO_TOTAL
        {
            return Err(BentoError::InvalidPresetRatios {
                left: self.left,
                center: self.center,
                right: self.right,
            });
        }
        Ok(())
    }
}

/// Center-column row weights (`gantt` / `execution`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowWeights {
    #[serde(default = "default_gantt_weight")]
    pub gantt: u16,
    #[serde(default = "default_execution_weight")]
    pub execution: u16,
}

const fn default_gantt_weight() -> u16 {
    70
}

const fn default_execution_weight() -> u16 {
    30
}

impl Default for RowWeights {
    fn default() -> Self {
        Self {
            gantt: default_gantt_weight(),
            execution: default_execution_weight(),
        }
    }
}

impl RowWeights {
    pub fn validate(self) -> Result<(), BentoError> {
        if !(1..=1000).contains(&self.gantt) || !(1..=1000).contains(&self.execution) {
            return Err(BentoError::InvalidRowWeights {
                gantt: self.gantt,
                execution: self.execution,
            });
        }
        Ok(())
    }
}

/// Serialized configuration for Preset auto-format mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetLayoutSpec {
    pub kind: PresetKind,
    #[serde(default)]
    pub ratios: PresetRatios,
    #[serde(default)]
    pub row_weights: RowWeights,
    #[serde(default)]
    pub collapsed: Vec<String>,
    #[serde(default)]
    pub slot_bindings: BTreeMap<String, String>,
}

impl PresetLayoutSpec {
    pub fn new(kind: PresetKind) -> Self {
        Self {
            kind,
            ratios: PresetRatios::default(),
            row_weights: RowWeights::default(),
            collapsed: Vec::new(),
            slot_bindings: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<(), BentoError> {
        self.ratios.validate()?;
        self.row_weights.validate()?;
        if self.collapsed.len() > MAX_COLLAPSED_SLOTS {
            return Err(BentoError::Invalid(format!(
                "collapsed slots exceed {MAX_COLLAPSED_SLOTS}"
            )));
        }
        let valid_slots: BTreeSet<&str> = preset_slots(self.kind).iter().copied().collect();
        let mut seen = BTreeSet::new();
        for name in &self.collapsed {
            if name.is_empty() {
                return Err(BentoError::EmptySlotId);
            }
            if !valid_slots.contains(name.as_str()) {
                return Err(BentoError::UnknownSlot(name.clone()));
            }
            if !seen.insert(name.as_str()) {
                return Err(BentoError::DuplicateSlot(name.clone()));
            }
        }
        if self.slot_bindings.len() > MAX_SLOT_BINDINGS {
            return Err(BentoError::Invalid(format!(
                "slot bindings exceed {MAX_SLOT_BINDINGS}"
            )));
        }
        for (slot, block) in &self.slot_bindings {
            if slot.is_empty() || block.is_empty() {
                return Err(BentoError::EmptySlotId);
            }
            if !valid_slots.contains(slot.as_str()) {
                return Err(BentoError::UnknownSlot(slot.clone()));
            }
        }
        Ok(())
    }
}

/// Filter applied to the Headless Agent Dashboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DashboardFilter {
    #[default]
    All,
    Running,
    Attention,
    Linked,
    Standalone,
}

/// Serialized configuration for Dashboard + Relation DAG mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardLayoutSpec {
    #[serde(default)]
    pub filter: DashboardFilter,
    #[serde(default)]
    pub selected_agent: Option<String>,
    #[serde(default = "default_true")]
    pub headless_suspend_vt: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for DashboardLayoutSpec {
    fn default() -> Self {
        Self {
            filter: DashboardFilter::All,
            selected_agent: None,
            headless_suspend_vt: true,
        }
    }
}

impl DashboardLayoutSpec {
    pub fn validate(&self) -> Result<(), BentoError> {
        if self.selected_agent.as_deref() == Some("") {
            return Err(BentoError::EmptySlotId);
        }
        Ok(())
    }
}

/// Orientation of a Freeform split node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// Side used for insertion, wrapping, and placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub const fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Horizontal,
            Self::Up | Self::Down => Axis::Vertical,
        }
    }

    pub const fn is_leading(self) -> bool {
        matches!(self, Self::Left | Self::Up)
    }
}

/// Axis-aligned rectangle in logical units (pixels or terminal cells).
#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn center_x(&self) -> f32 {
        self.x + self.w * 0.5
    }

    pub fn center_y(&self) -> f32 {
        self.y + self.h * 0.5
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }

    pub fn split(&self, axis: Axis, ratio: f32, gap: f32) -> (Rect, Rect) {
        let gap = gap.max(0.0);
        match axis {
            Axis::Horizontal => {
                let gap = gap.min(self.w);
                let avail = self.w - gap;
                let first = avail * ratio;
                let second = avail - first;
                (
                    Rect::new(self.x, self.y, first, self.h),
                    Rect::new(self.x + first + gap, self.y, second, self.h),
                )
            }
            Axis::Vertical => {
                let gap = gap.min(self.h);
                let avail = self.h - gap;
                let first = avail * ratio;
                let second = avail - first;
                (
                    Rect::new(self.x, self.y, self.w, first),
                    Rect::new(self.x, self.y + first + gap, self.w, second),
                )
            }
        }
    }

    pub fn centered(&self, scale: f32) -> Rect {
        let w = self.w * scale;
        let h = self.h * scale;
        Rect::new(
            self.x + (self.w - w) * 0.5,
            self.y + (self.h - h) * 0.5,
            w,
            h,
        )
    }
}

/// Draggable divider gutter for one split node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Divider {
    pub node: NodeId,
    pub axis: Axis,
    pub gutter: Rect,
    pub span: Rect,
}

/// Binary split-tree node for Freeform BentoBox layouts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FreeformNode {
    Leaf {
        slot_id: String,
    },
    Split {
        #[serde(default)]
        id: NodeId,
        axis: Axis,
        ratio: f32,
        first: Box<FreeformNode>,
        second: Box<FreeformNode>,
    },
}

fn placeholder() -> FreeformNode {
    FreeformNode::Leaf {
        slot_id: String::new(),
    }
}

impl Drop for FreeformNode {
    fn drop(&mut self) {
        let FreeformNode::Split { first, second, .. } = self else {
            return;
        };
        let mut stack = vec![
            std::mem::replace(first.as_mut(), placeholder()),
            std::mem::replace(second.as_mut(), placeholder()),
        ];
        while let Some(mut node) = stack.pop() {
            if let FreeformNode::Split { first, second, .. } = &mut node {
                stack.push(std::mem::replace(first.as_mut(), placeholder()));
                stack.push(std::mem::replace(second.as_mut(), placeholder()));
            }
        }
    }
}

impl FreeformNode {
    pub fn leaf(slot_id: impl Into<String>) -> Self {
        Self::Leaf {
            slot_id: slot_id.into(),
        }
    }

    pub fn leaf_count(&self) -> usize {
        let mut count = 0usize;
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            match node {
                Self::Leaf { .. } => count += 1,
                Self::Split { first, second, .. } => {
                    stack.push(second);
                    stack.push(first);
                }
            }
        }
        count
    }

    pub fn for_each_slot<'a>(&'a self, f: &mut impl FnMut(&'a str)) {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            match node {
                Self::Leaf { slot_id } => f(slot_id),
                Self::Split { first, second, .. } => {
                    stack.push(second);
                    stack.push(first);
                }
            }
        }
    }

    pub fn contains(&self, slot_id: &str) -> bool {
        let mut found = false;
        self.for_each_slot(&mut |s| {
            if s == slot_id {
                found = true;
            }
        });
        found
    }

    fn split_with(&mut self, slot_id: String, dir: Direction, split_id: NodeId) {
        let old = std::mem::replace(self, placeholder());
        let new_leaf = Box::new(Self::Leaf { slot_id });
        let (first, second) = if dir.is_leading() {
            (new_leaf, Box::new(old))
        } else {
            (Box::new(old), new_leaf)
        };
        *self = Self::Split {
            id: split_id,
            axis: dir.axis(),
            ratio: 0.5,
            first,
            second,
        };
    }

    fn find_split_mut(&mut self, id: NodeId) -> Option<&mut FreeformNode> {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if matches!(node, Self::Split { id: nid, .. } if *nid == id) {
                return Some(node);
            }
            if let Self::Split { first, second, .. } = node {
                stack.push(second);
                stack.push(first);
            }
        }
        None
    }

    fn find_leaf_mut(&mut self, slot_id: &str) -> Option<&mut FreeformNode> {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if matches!(node, Self::Leaf { slot_id: s } if s == slot_id) {
                return Some(node);
            }
            if let Self::Split { first, second, .. } = node {
                stack.push(second);
                stack.push(first);
            }
        }
        None
    }

    fn remove_descendant(&mut self, slot_id: &str) -> bool {
        let is_target = |n: &FreeformNode| matches!(n, Self::Leaf { slot_id: s } if s == slot_id);
        let mut stack = vec![self];
        while let Some(cur) = stack.pop() {
            let keep = match cur {
                Self::Split { first, second, .. } if is_target(first) => {
                    Some(std::mem::replace(second.as_mut(), placeholder()))
                }
                Self::Split { first, second, .. } if is_target(second) => {
                    Some(std::mem::replace(first.as_mut(), placeholder()))
                }
                _ => None,
            };
            if let Some(keep) = keep {
                *cur = keep;
                return true;
            }
            if let Self::Split { first, second, .. } = cur {
                stack.push(second);
                stack.push(first);
            }
        }
        false
    }

    fn validate_tree(&self) -> Result<HashSet<String>, BentoError> {
        let mut slots = HashSet::new();
        let mut split_ids = HashSet::new();
        let mut total_nodes = 0usize;
        let mut stack = vec![(self, 1usize)];
        while let Some((node, depth)) = stack.pop() {
            if depth > MAX_FREEFORM_DEPTH {
                return Err(BentoError::MaxDepthExceeded(MAX_FREEFORM_DEPTH));
            }
            total_nodes += 1;
            if total_nodes > MAX_FREEFORM_NODES {
                return Err(BentoError::MaxNodesExceeded(MAX_FREEFORM_NODES));
            }
            match node {
                Self::Leaf { slot_id } => {
                    if slot_id.is_empty() {
                        return Err(BentoError::EmptySlotId);
                    }
                    if !slots.insert(slot_id.clone()) {
                        return Err(BentoError::DuplicateSlot(slot_id.clone()));
                    }
                }
                Self::Split {
                    id,
                    ratio,
                    first,
                    second,
                    ..
                } => {
                    if !ratio.is_finite() || !(MIN_RATIO..=MAX_RATIO).contains(ratio) {
                        return Err(BentoError::InvalidRatio(*ratio));
                    }
                    if *id != 0 && !split_ids.insert(*id) {
                        return Err(BentoError::Invalid(format!("duplicate split id {id}")));
                    }
                    stack.push((second, depth + 1));
                    stack.push((first, depth + 1));
                }
            }
        }
        Ok(slots)
    }
}

/// Serialized configuration for Freeform BentoBox mode.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreeformLayoutSpec {
    #[serde(default)]
    pub root: Option<FreeformNode>,
    #[serde(default)]
    pub magnified: Option<String>,
}

impl FreeformLayoutSpec {
    pub fn validate(&self) -> Result<(), BentoError> {
        let slots = match &self.root {
            Some(root) => root.validate_tree()?,
            None => HashSet::new(),
        };
        if let Some(m) = &self.magnified {
            if m.is_empty() {
                return Err(BentoError::EmptySlotId);
            }
            if !slots.contains(m) {
                return Err(BentoError::UnknownSlot(m.clone()));
            }
        }
        Ok(())
    }
}

/// Cross-project `BentoLayoutSpec` v1 (`zenterm` ↔ `zenpi`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BentoLayoutSpec {
    pub schema_version: u32,
    pub mode: PageViewMode,
    #[serde(default)]
    pub preset: Option<PresetLayoutSpec>,
    #[serde(default)]
    pub freeform: Option<FreeformLayoutSpec>,
    #[serde(default)]
    pub dashboard: Option<DashboardLayoutSpec>,
}

/// Result of binding freeform/existing blocks onto preset slots without restarts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetMapping {
    pub bound: BTreeMap<String, String>,
    pub overflow: Vec<String>,
}

/// Map running blocks into named preset slots while keeping existing bindings
/// intact and placing extras in `overflow` so zero running blocks are killed.
pub fn map_blocks_to_preset(
    blocks: &[String],
    preset_slots: &[&str],
    existing: &BTreeMap<String, String>,
) -> PresetMapping {
    let available: HashSet<&str> = blocks.iter().map(String::as_str).collect();
    let valid_slots: HashSet<&str> = preset_slots.iter().copied().collect();
    let mut bound = BTreeMap::new();
    let mut used_blocks: HashSet<&str> = HashSet::new();

    for (slot, block) in existing {
        if valid_slots.contains(slot.as_str())
            && available.contains(block.as_str())
            && used_blocks.insert(block.as_str())
        {
            bound.insert(slot.clone(), block.clone());
        }
    }

    for slot in preset_slots {
        if !bound.contains_key(*slot) && available.contains(*slot) && used_blocks.insert(*slot) {
            bound.insert((*slot).to_owned(), (*slot).to_owned());
        }
    }

    let mut remaining_slots = preset_slots
        .iter()
        .copied()
        .filter(|s| !bound.contains_key(*s))
        .collect::<Vec<_>>()
        .into_iter();
    let mut overflow = Vec::new();
    for block in blocks {
        if used_blocks.contains(block.as_str()) {
            continue;
        }
        if let Some(slot) = remaining_slots.next() {
            used_blocks.insert(block.as_str());
            bound.insert(slot.to_owned(), block.clone());
        } else {
            overflow.push(block.clone());
        }
    }

    PresetMapping { bound, overflow }
}

impl BentoLayoutSpec {
    pub fn preset_default(kind: PresetKind) -> Self {
        Self {
            schema_version: BENTO_SCHEMA_VERSION,
            mode: PageViewMode::Preset,
            preset: Some(PresetLayoutSpec::new(kind)),
            freeform: None,
            dashboard: None,
        }
    }

    pub fn freeform_default(freeform: FreeformLayoutSpec) -> Self {
        Self {
            schema_version: BENTO_SCHEMA_VERSION,
            mode: PageViewMode::Freeform,
            preset: None,
            freeform: Some(freeform),
            dashboard: None,
        }
    }

    pub fn dashboard_default() -> Self {
        Self {
            schema_version: BENTO_SCHEMA_VERSION,
            mode: PageViewMode::Dashboard,
            preset: None,
            freeform: None,
            dashboard: Some(DashboardLayoutSpec::default()),
        }
    }

    /// Fail-closed validation of schema version, bounds, ratios, and node invariants.
    pub fn validate(&self) -> Result<(), BentoError> {
        if self.schema_version != BENTO_SCHEMA_VERSION {
            return Err(BentoError::SchemaVersion {
                found: self.schema_version,
                expected: BENTO_SCHEMA_VERSION,
            });
        }
        if let Some(preset) = &self.preset {
            preset.validate()?;
        }
        if let Some(freeform) = &self.freeform {
            freeform.validate()?;
        }
        if let Some(dashboard) = &self.dashboard {
            dashboard.validate()?;
        }
        Ok(())
    }

    /// Decode a bounded JSON payload and validate fail-closed.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, BentoError> {
        if bytes.len() > MAX_BENTO_SPEC_BYTES {
            return Err(BentoError::SpecTooLarge {
                found: bytes.len(),
                max: MAX_BENTO_SPEC_BYTES,
            });
        }
        let spec: Self =
            serde_json::from_slice(bytes).map_err(|e| BentoError::Json(e.to_string()))?;
        spec.validate()?;
        Ok(spec)
    }

    /// Validate and encode as bounded pretty JSON.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, BentoError> {
        self.validate()?;
        let mut bytes =
            serde_json::to_vec_pretty(self).map_err(|e| BentoError::Json(e.to_string()))?;
        bytes.push(b'\n');
        if bytes.len() > MAX_BENTO_SPEC_BYTES {
            return Err(BentoError::SpecTooLarge {
                found: bytes.len(),
                max: MAX_BENTO_SPEC_BYTES,
            });
        }
        Ok(bytes)
    }

    /// Zero-restart switch across `Freeform`, `Preset`, and `Dashboard`.
    /// Preserves inactive mode specs so switching back restores saved geometry.
    pub fn switch_mode(
        &mut self,
        target: PageViewMode,
        preset_kind: Option<PresetKind>,
        preset_slots: &[&str],
    ) -> PresetMapping {
        match target {
            PageViewMode::Preset => {
                let kind = preset_kind
                    .or_else(|| self.preset.as_ref().map(|p| p.kind))
                    .unwrap_or(PresetKind::Project);
                let mut preset = self
                    .preset
                    .take()
                    .unwrap_or_else(|| PresetLayoutSpec::new(kind));
                preset.kind = kind;
                let source_slots = self
                    .freeform
                    .as_ref()
                    .and_then(|f| f.root.as_ref())
                    .map(|root| {
                        let mut out = Vec::new();
                        root.for_each_slot(&mut |s| out.push(s.to_owned()));
                        out
                    })
                    .unwrap_or_else(|| preset.slot_bindings.values().cloned().collect());
                let mapping =
                    map_blocks_to_preset(&source_slots, preset_slots, &preset.slot_bindings);
                preset.slot_bindings = mapping.bound.clone();
                self.preset = Some(preset);
                self.mode = PageViewMode::Preset;
                mapping
            }
            PageViewMode::Freeform => {
                let mut freeform = self.freeform.take().unwrap_or_default();
                let bound = self
                    .preset
                    .as_ref()
                    .map(|p| p.slot_bindings.clone())
                    .unwrap_or_default();
                if freeform.root.is_none() && !bound.is_empty() {
                    let blocks: Vec<String> = bound.values().cloned().collect();
                    let mut layout = FreeformLayout::new();
                    let cols = blocks.len().clamp(1, PLACE_MAX_COLUMNS) as u8;
                    let rows = blocks.len().div_ceil(cols as usize).max(1) as u8;
                    if layout.tile_grid(&blocks, rows, cols).is_ok() {
                        freeform = layout.to_spec();
                    }
                }
                self.freeform = Some(freeform);
                self.mode = PageViewMode::Freeform;
                PresetMapping {
                    bound,
                    overflow: Vec::new(),
                }
            }
            PageViewMode::Dashboard => {
                if self.dashboard.is_none() {
                    self.dashboard = Some(DashboardLayoutSpec::default());
                }
                self.mode = PageViewMode::Dashboard;
                PresetMapping {
                    bound: BTreeMap::new(),
                    overflow: Vec::new(),
                }
            }
        }
    }
}

/// Tuning parameters for [`optimize_grid_dims`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridOptions {
    pub min_cols: u16,
    pub min_rows: u16,
    pub target_aspect: f32,
    pub gap_px: f32,
    pub header_px: f32,
    pub pad_x_px: f32,
    pub pad_y_px: f32,
    pub rows: Option<u8>,
    pub cols: Option<u8>,
}

impl Default for GridOptions {
    fn default() -> Self {
        Self {
            min_cols: 40,
            min_rows: 12,
            target_aspect: 1.6,
            gap_px: 4.0,
            header_px: 24.0,
            pad_x_px: 28.0,
            pad_y_px: 16.0,
            rows: None,
            cols: None,
        }
    }
}

/// Optimal `(rows, cols)` plan returned by [`optimize_grid_dims`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GridPlan {
    pub rows: u8,
    pub cols: u8,
    pub pane_w: f32,
    pub pane_h: f32,
    pub pane_cols: u16,
    pub pane_rows: u16,
    pub empty_slots: usize,
    pub meets_minimums: bool,
    pub score: f64,
}

/// Compute the optimal symmetric `(rows, cols)` grid for `n` panes.
pub fn optimize_grid_dims(
    n: usize,
    viewport_px: (f32, f32),
    cell_px: (f32, f32),
    opts: GridOptions,
) -> GridPlan {
    let n = n.clamp(1, MAX_GRID_BLOCKS);
    let vw = viewport_px.0.max(1.0);
    let vh = viewport_px.1.max(1.0);
    let cw = if cell_px.0.is_finite() && cell_px.0 > 0.0 {
        cell_px.0
    } else {
        7.8
    };
    let ch = if cell_px.1.is_finite() && cell_px.1 > 0.0 {
        cell_px.1
    } else {
        16.0
    };
    let gap = opts.gap_px.max(0.0);
    let header = opts.header_px.max(0.0);
    let pad_x = opts.pad_x_px.max(0.0);
    let pad_y = opts.pad_y_px.max(0.0);
    let target = if opts.target_aspect.is_finite() && opts.target_aspect > 0.05 {
        f64::from(opts.target_aspect)
    } else {
        1.6
    };

    let mut candidates = Vec::new();
    match (opts.rows, opts.cols) {
        (Some(r), Some(c)) => {
            let r = usize::from(r.max(1));
            let c = usize::from(c.max(1));
            let c = if r * c < n { n.div_ceil(r) } else { c };
            candidates.push((r, c));
        }
        (Some(r), None) => {
            let r = usize::from(r.max(1));
            candidates.push((r, n.div_ceil(r).max(1)));
        }
        (None, Some(c)) => {
            let c = usize::from(c.max(1));
            candidates.push((n.div_ceil(c).max(1), c));
        }
        (None, None) => {
            for r in 1..=n {
                let c = n.div_ceil(r);
                if !candidates.contains(&(r, c)) {
                    candidates.push((r, c));
                }
            }
            for c in 1..=n {
                let r = n.div_ceil(c);
                if !candidates.contains(&(r, c)) {
                    candidates.push((r, c));
                }
            }
        }
    }

    let evaluate = |(r, c): (usize, usize)| -> GridPlan {
        let pane_w = ((vw - (c.saturating_sub(1) as f32) * gap) / c as f32).max(1.0);
        let pane_h = ((vh - (r.saturating_sub(1) as f32) * gap) / r as f32).max(1.0);
        let text_w = (pane_w - pad_x).max(0.0);
        let text_h = (pane_h - header - pad_y).max(0.0);
        let pane_cols = ((text_w / cw).floor() as u32).min(u32::from(u16::MAX)) as u16;
        let pane_rows = ((text_h / ch).floor() as u32).min(u32::from(u16::MAX)) as u16;
        let empty_slots = (r * c).saturating_sub(n);
        let meets_minimums = pane_cols >= opts.min_cols && pane_rows >= opts.min_rows;
        let usable_area = f64::from(pane_cols.max(1)) * f64::from(pane_rows.max(1));
        let aspect = f64::from(pane_cols.max(1)) / f64::from(pane_rows.max(1));
        let aspect_fit = (aspect / target).min(target / aspect).clamp(0.0, 1.0);
        let waste_factor = (n as f64) / ((r * c) as f64);
        let base = usable_area * aspect_fit * waste_factor;
        let score = if meets_minimums {
            1_000_000.0 + base
        } else {
            let col_gap = f64::from(opts.min_cols.saturating_sub(pane_cols))
                / f64::from(opts.min_cols.max(1));
            let row_gap = f64::from(opts.min_rows.saturating_sub(pane_rows))
                / f64::from(opts.min_rows.max(1));
            base / (1.0 + 10.0 * (col_gap + row_gap))
        };
        GridPlan {
            rows: u8::try_from(r).unwrap_or(u8::MAX),
            cols: u8::try_from(c).unwrap_or(u8::MAX),
            pane_w,
            pane_h,
            pane_cols,
            pane_rows,
            empty_slots,
            meets_minimums,
            score,
        }
    };

    let mut best: Option<GridPlan> = None;
    for pair in candidates {
        let plan = evaluate(pair);
        let better = match best {
            None => true,
            Some(cur) => {
                let diff = plan.score - cur.score;
                if diff.abs() > 1e-6 {
                    diff > 0.0
                } else if plan.empty_slots != cur.empty_slots {
                    plan.empty_slots < cur.empty_slots
                } else if plan.pane_cols != cur.pane_cols {
                    plan.pane_cols > cur.pane_cols
                } else {
                    plan.rows < cur.rows
                }
            }
        };
        if better {
            best = Some(plan);
        }
    }
    best.unwrap_or_else(|| evaluate((1, 1)))
}

/// Snap `pos` onto the nearest of `lines` within `dist`, otherwise unchanged.
pub fn snap(pos: f32, lines: &[f32], dist: f32) -> f32 {
    lines
        .iter()
        .copied()
        .map(|l| (l, (l - pos).abs()))
        .filter(|(_, d)| *d <= dist)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(pos, |(l, _)| l)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum NodeKey<'a> {
    Split(NodeId),
    Leaf(&'a str),
}

fn node_key(node: &FreeformNode) -> NodeKey<'_> {
    match node {
        FreeformNode::Split { id, .. } => NodeKey::Split(*id),
        FreeformNode::Leaf { slot_id } => NodeKey::Leaf(slot_id),
    }
}

fn precompute_cells(root: &FreeformNode) -> HashMap<NodeKey<'_>, (usize, usize)> {
    let mut order = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        order.push(node);
        if let FreeformNode::Split { first, second, .. } = node {
            stack.push(first);
            stack.push(second);
        }
    }
    let mut counts = HashMap::with_capacity(order.len());
    for node in order.into_iter().rev() {
        match node {
            FreeformNode::Leaf { slot_id } => {
                counts.insert(NodeKey::Leaf(slot_id), (1usize, 1usize));
            }
            FreeformNode::Split {
                id,
                axis,
                first,
                second,
                ..
            } => {
                let (fh, fv) = counts.get(&node_key(first)).copied().unwrap_or((1, 1));
                let (sh, sv) = counts.get(&node_key(second)).copied().unwrap_or((1, 1));
                let pair = match axis {
                    Axis::Horizontal => (fh + sh, 1),
                    Axis::Vertical => (1, fv + sv),
                };
                counts.insert(NodeKey::Split(*id), pair);
            }
        }
    }
    counts
}

fn cached_cells(
    counts: &HashMap<NodeKey<'_>, (usize, usize)>,
    node: &FreeformNode,
    axis: Axis,
) -> usize {
    let (h, v) = counts.get(&node_key(node)).copied().unwrap_or((1, 1));
    match axis {
        Axis::Horizontal => h,
        Axis::Vertical => v,
    }
}

fn split_cells(rect: Rect, axis: Axis, ratio: f32, gap: f32, a: usize, b: usize) -> (Rect, Rect) {
    let gap = gap.max(0.0);
    let extent = match axis {
        Axis::Horizontal => rect.w,
        Axis::Vertical => rect.h,
    };
    let avail = extent - gap.min(extent);
    let inner = (a + b).saturating_sub(2) as f32 * gap;
    if avail <= inner || avail <= 0.0 {
        return rect.split(axis, ratio, gap);
    }
    let content = avail - inner;
    let first = content * ratio + a.saturating_sub(1) as f32 * gap;
    rect.split(axis, (first / avail).clamp(0.0, 1.0), gap)
}

fn split_node_cached(
    node: &FreeformNode,
    rect: Rect,
    gap: f32,
    counts: &HashMap<NodeKey<'_>, (usize, usize)>,
) -> Option<(Rect, Rect)> {
    let FreeformNode::Split {
        axis,
        ratio,
        first,
        second,
        ..
    } = node
    else {
        return None;
    };
    Some(split_cells(
        rect,
        *axis,
        *ratio,
        gap,
        cached_cells(counts, first, *axis),
        cached_cells(counts, second, *axis),
    ))
}

fn along(r: Rect, axis: Axis) -> (f32, f32) {
    match axis {
        Axis::Horizontal => (r.x, r.w),
        Axis::Vertical => (r.y, r.h),
    }
}

fn cells(node: &FreeformNode, axis: Axis) -> usize {
    let mut total = 0usize;
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        match cur {
            FreeformNode::Split {
                axis: a,
                first,
                second,
                ..
            } if *a == axis => {
                stack.push(second);
                stack.push(first);
            }
            _ => total += 1,
        }
    }
    total
}

fn min_extent(root: &FreeformNode, axis: Axis, min: (f32, f32), gap: f32) -> f32 {
    let leaf_min = match axis {
        Axis::Horizontal => min.0,
        Axis::Vertical => min.1,
    };
    let mut order = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        order.push(node);
        if let FreeformNode::Split { first, second, .. } = node {
            stack.push(first);
            stack.push(second);
        }
    }
    let mut vals: HashMap<NodeKey<'_>, f32> = HashMap::with_capacity(order.len());
    for node in order.into_iter().rev() {
        let v = match node {
            FreeformNode::Leaf { .. } => leaf_min,
            FreeformNode::Split {
                axis: a,
                first,
                second,
                ..
            } => {
                let f = vals.get(&node_key(first)).copied().unwrap_or(leaf_min);
                let s = vals.get(&node_key(second)).copied().unwrap_or(leaf_min);
                if *a == axis { f + gap + s } else { f.max(s) }
            }
        };
        vals.insert(node_key(node), v);
    }
    vals.get(&node_key(root)).copied().unwrap_or(leaf_min)
}

fn find_split(root: &FreeformNode, id: NodeId) -> Option<&FreeformNode> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if matches!(node, FreeformNode::Split { id: nid, .. } if *nid == id) {
            return Some(node);
        }
        if let FreeformNode::Split { first, second, .. } = node {
            stack.push(second);
            stack.push(first);
        }
    }
    None
}

fn path_to_split(root: &FreeformNode, id: NodeId) -> Option<Vec<&FreeformNode>> {
    let mut parent: HashMap<NodeKey<'_>, &FreeformNode> = HashMap::new();
    let mut stack = vec![root];
    let mut found = None;
    while let Some(node) = stack.pop() {
        if matches!(node, FreeformNode::Split { id: nid, .. } if *nid == id) {
            found = Some(node);
            break;
        }
        if let FreeformNode::Split { first, second, .. } = node {
            parent.insert(node_key(second), node);
            parent.insert(node_key(first), node);
            stack.push(second);
            stack.push(first);
        }
    }
    let mut cur = found?;
    let mut path = vec![cur];
    while let Some(&p) = parent.get(&node_key(cur)) {
        path.push(p);
        cur = p;
    }
    path.reverse();
    Some(path)
}

fn path_to_leaf<'a>(root: &'a FreeformNode, slot_id: &str) -> Option<Vec<&'a FreeformNode>> {
    let mut parent: HashMap<NodeKey<'a>, &'a FreeformNode> = HashMap::new();
    let mut stack = vec![root];
    let mut found = None;
    while let Some(node) = stack.pop() {
        if matches!(node, FreeformNode::Leaf { slot_id: s } if s == slot_id) {
            found = Some(node);
            break;
        }
        if let FreeformNode::Split { first, second, .. } = node {
            parent.insert(node_key(second), node);
            parent.insert(node_key(first), node);
            stack.push(second);
            stack.push(first);
        }
    }
    let mut cur = found?;
    let mut path = vec![cur];
    while let Some(&p) = parent.get(&node_key(cur)) {
        path.push(p);
        cur = p;
    }
    path.reverse();
    Some(path)
}

fn rect_of_split(root: &FreeformNode, bounds: Rect, gap: f32, id: NodeId) -> Option<Rect> {
    let counts = precompute_cells(root);
    let mut stack = vec![(root, bounds)];
    while let Some((node, r)) = stack.pop() {
        if matches!(node, FreeformNode::Split { id: nid, .. } if *nid == id) {
            return Some(r);
        }
        if let FreeformNode::Split { first, second, .. } = node {
            let (a, b) = split_node_cached(node, r, gap, &counts)?;
            stack.push((second, b));
            stack.push((first, a));
        }
    }
    None
}

fn cell_slot_keys(root: &FreeformNode, axis: Axis, out: &mut Vec<String>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            FreeformNode::Split {
                axis: a,
                first,
                second,
                ..
            } if *a == axis => {
                stack.push(second);
                stack.push(first);
            }
            FreeformNode::Leaf { slot_id } => out.push(format!("L:{slot_id}")),
            FreeformNode::Split { id, .. } => out.push(format!("S:{id}")),
        }
    }
}

fn count_cells_along(node: &FreeformNode, axis: Axis) -> usize {
    cells(node, axis)
}

fn owned_key(node: &FreeformNode) -> String {
    match node {
        FreeformNode::Leaf { slot_id } => format!("L:{slot_id}"),
        FreeformNode::Split { id, .. } => format!("S:{id}"),
    }
}

fn collect_shares(root: &FreeformNode, axis: Axis, scale: f32, out: &mut HashMap<String, f32>) {
    let mut stack = vec![(root, scale)];
    while let Some((node, s)) = stack.pop() {
        match node {
            FreeformNode::Split {
                axis: a,
                ratio,
                first,
                second,
                ..
            } if *a == axis => {
                stack.push((second, s * (1.0 - ratio)));
                stack.push((first, s * ratio));
            }
            _ => {
                out.insert(owned_key(node), s);
            }
        }
    }
}

fn set_shares(root: &mut FreeformNode, axis: Axis, share: &HashMap<String, f32>) {
    let mut order = Vec::new();
    let mut stack = vec![&*root];
    while let Some(node) = stack.pop() {
        order.push(owned_key(node));
        if let FreeformNode::Split {
            axis: a,
            first,
            second,
            ..
        } = node
            && *a == axis
        {
            stack.push(first);
            stack.push(second);
        }
    }
    let mut totals: HashMap<String, f32> = HashMap::with_capacity(order.len());
    let mut lookup: HashMap<String, (Axis, String, String)> = HashMap::new();
    let mut s2 = vec![&*root];
    while let Some(node) = s2.pop() {
        if let FreeformNode::Split {
            axis: a,
            first,
            second,
            ..
        } = node
            && *a == axis
        {
            lookup.insert(owned_key(node), (*a, owned_key(first), owned_key(second)));
            s2.push(first);
            s2.push(second);
        }
    }
    for key in order.into_iter().rev() {
        let total = if let Some((_, fk, sk)) = lookup.get(&key) {
            totals.get(fk).copied().unwrap_or(0.0) + totals.get(sk).copied().unwrap_or(0.0)
        } else {
            share.get(&key).copied().unwrap_or(0.0)
        };
        totals.insert(key, total);
    }

    let mut mstack = vec![root];
    while let Some(node) = mstack.pop() {
        if let FreeformNode::Split {
            axis: a,
            ratio,
            first,
            second,
            ..
        } = node
            && *a == axis
        {
            let f = totals.get(&owned_key(first)).copied().unwrap_or(0.0);
            let s = totals.get(&owned_key(second)).copied().unwrap_or(0.0);
            if f + s > 0.0 {
                *ratio = (f / (f + s)).clamp(MIN_RATIO, MAX_RATIO);
            }
            mstack.push(second.as_mut());
            mstack.push(first.as_mut());
        }
    }
}

fn balance_subtree(root: &mut FreeformNode, single_axis: Option<Axis>) {
    let mut ratios: Vec<(NodeId, f32)> = Vec::new();
    {
        let counts = precompute_cells(root);
        let mut stack = vec![&*root];
        while let Some(cur) = stack.pop() {
            if let FreeformNode::Split {
                id,
                axis,
                first,
                second,
                ..
            } = cur
            {
                if single_axis.is_some_and(|want| want != *axis) {
                    continue;
                }
                let ca = cached_cells(&counts, first, *axis) as f32;
                let cb = cached_cells(&counts, second, *axis) as f32;
                ratios.push((*id, (ca / (ca + cb)).clamp(MIN_RATIO, MAX_RATIO)));
                stack.push(second);
                stack.push(first);
            }
        }
    }
    for (id, r) in ratios {
        if let Some(FreeformNode::Split { ratio, .. }) = root.find_split_mut(id) {
            *ratio = r;
        }
    }
}

fn balanced_chain(
    mut nodes: Vec<FreeformNode>,
    axis: Axis,
    alloc: &mut impl FnMut() -> NodeId,
) -> FreeformNode {
    debug_assert!(!nodes.is_empty());
    if nodes.len() == 1 {
        return nodes.pop().expect("single node");
    }
    let mid = nodes.len() / 2;
    let right = nodes.split_off(mid);
    let left_count = nodes.len();
    let total = left_count + right.len();
    let id = alloc();
    let first = balanced_chain(nodes, axis, alloc);
    let second = balanced_chain(right, axis, alloc);
    FreeformNode::Split {
        id,
        axis,
        ratio: (left_count as f32 / total as f32).clamp(MIN_RATIO, MAX_RATIO),
        first: Box::new(first),
        second: Box::new(second),
    }
}

fn assign_missing_split_ids(root: &mut FreeformNode) -> NodeId {
    let mut max_id = 0u64;
    let mut stack = vec![&*root];
    while let Some(node) = stack.pop() {
        if let FreeformNode::Split {
            id, first, second, ..
        } = node
        {
            max_id = max_id.max(*id);
            stack.push(second);
            stack.push(first);
        }
    }
    let mut next_id = max_id.saturating_add(1);
    let mut mstack = vec![root];
    while let Some(node) = mstack.pop() {
        if let FreeformNode::Split {
            id, first, second, ..
        } = node
        {
            if *id == 0 {
                *id = next_id;
                next_id = next_id.saturating_add(1);
            }
            mstack.push(second.as_mut());
            mstack.push(first.as_mut());
        }
    }
    next_id
}

/// Complete Freeform BentoBox layout engine mirroring `zenterm-layout`.
#[derive(Clone, Debug, PartialEq)]
pub struct FreeformLayout {
    root: Option<FreeformNode>,
    focus_stack: Vec<String>,
    magnified: Option<String>,
    ephemeral: Option<String>,
    next_node_id: NodeId,
}

impl Default for FreeformLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl FreeformLayout {
    pub fn new() -> Self {
        Self {
            root: None,
            focus_stack: Vec::new(),
            magnified: None,
            ephemeral: None,
            next_node_id: 1,
        }
    }

    pub fn root(&self) -> Option<&FreeformNode> {
        self.root.as_ref()
    }

    pub fn focused(&self) -> Option<&str> {
        self.focus_stack.first().map(String::as_str)
    }

    pub fn magnified(&self) -> Option<&str> {
        self.magnified.as_deref()
    }

    pub fn ephemeral(&self) -> Option<&str> {
        self.ephemeral.as_deref()
    }

    pub fn slots(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.for_each_slot(&mut |s| out.push(s.to_owned()));
        }
        out
    }

    pub fn contains(&self, slot_id: &str) -> bool {
        self.root.as_ref().is_some_and(|r| r.contains(slot_id))
    }

    fn alloc_id(&mut self) -> NodeId {
        let id = self.next_node_id;
        self.next_node_id = self.next_node_id.saturating_add(1);
        id
    }

    fn focus_front(&mut self, slot_id: &str) {
        self.focus_stack.retain(|s| s != slot_id);
        self.focus_stack.insert(0, slot_id.to_owned());
    }

    fn ensure_slot_available(&self, slot_id: &str) -> Result<(), BentoError> {
        if slot_id.is_empty() {
            return Err(BentoError::EmptySlotId);
        }
        if self.contains(slot_id) || self.ephemeral.as_deref() == Some(slot_id) {
            return Err(BentoError::DuplicateSlot(slot_id.to_owned()));
        }
        Ok(())
    }

    pub fn focus(&mut self, slot_id: &str) -> Result<(), BentoError> {
        if !self.contains(slot_id) {
            return Err(BentoError::UnknownSlot(slot_id.to_owned()));
        }
        self.focus_front(slot_id);
        Ok(())
    }

    pub fn toggle_magnify(&mut self, slot_id: &str) -> Result<bool, BentoError> {
        if !self.contains(slot_id) {
            return Err(BentoError::UnknownSlot(slot_id.to_owned()));
        }
        if self.magnified.as_deref() == Some(slot_id) {
            self.magnified = None;
            Ok(false)
        } else {
            self.magnified = Some(slot_id.to_owned());
            self.focus_front(slot_id);
            Ok(true)
        }
    }

    pub fn set_ephemeral(&mut self, slot_id: impl Into<String>) -> Result<(), BentoError> {
        let slot_id = slot_id.into();
        if slot_id.is_empty() {
            return Err(BentoError::EmptySlotId);
        }
        if self.contains(&slot_id) {
            return Err(BentoError::DuplicateSlot(slot_id));
        }
        self.ephemeral = Some(slot_id);
        Ok(())
    }

    pub fn clear_ephemeral(&mut self) -> Option<String> {
        self.ephemeral.take()
    }

    pub fn promote_ephemeral(&mut self, dir: Direction) -> Result<String, BentoError> {
        let slot_id = self.ephemeral.take().ok_or(BentoError::NoEphemeral)?;
        self.add_split(slot_id.clone(), None, dir)?;
        Ok(slot_id)
    }

    /// The split directly containing `slot_id`.
    pub fn parent_split(&self, slot_id: &str) -> Option<NodeId> {
        let root = self.root.as_ref()?;
        let path = path_to_leaf(root, slot_id)?;
        let parent = *path.get(path.len().checked_sub(2)?)?;
        match parent {
            FreeformNode::Split { id, .. } => Some(*id),
            FreeformNode::Leaf { .. } => None,
        }
    }

    fn chain_top_for_split(&self, split_id: NodeId, axis: Axis) -> Option<NodeId> {
        let path = path_to_split(self.root.as_ref()?, split_id)?;
        let mut top = split_id;
        for n in path.iter().rev().skip(1) {
            match n {
                FreeformNode::Split { id, axis: a, .. } if *a == axis => top = *id,
                _ => break,
            }
        }
        Some(top)
    }

    fn chain_shares(&self, top_id: NodeId, axis: Axis) -> HashMap<String, f32> {
        let mut out = HashMap::new();
        if let Some(node) = self.root.as_ref().and_then(|r| find_split(r, top_id)) {
            collect_shares(node, axis, 1.0, &mut out);
        }
        out
    }

    fn shares_before_wrap(
        &self,
        target_slot: &str,
        axis: Axis,
    ) -> (Option<NodeId>, HashMap<String, f32>) {
        if let Some(parent_id) = self.parent_split(target_slot)
            && let Some(top_id) = self.chain_top_for_split(parent_id, axis)
            && self
                .root
                .as_ref()
                .and_then(|r| find_split(r, parent_id))
                .is_some_and(|n| matches!(n, FreeformNode::Split { axis: a, .. } if *a == axis))
        {
            return (Some(top_id), self.chain_shares(top_id, axis));
        }
        let mut m = HashMap::new();
        m.insert(format!("L:{target_slot}"), 1.0);
        (None, m)
    }

    fn proportion_new_cell(&mut self, slot_id: &str, axis: Axis, before: &HashMap<String, f32>) {
        let Some(parent_id) = self.parent_split(slot_id) else {
            return;
        };
        let Some(top_id) = self.chain_top_for_split(parent_id, axis) else {
            return;
        };
        let new_key = format!("L:{slot_id}");
        let mut cells_keys = Vec::new();
        if let Some(node) = self.root.as_ref().and_then(|r| find_split(r, top_id)) {
            cell_slot_keys(node, axis, &mut cells_keys);
        }
        let n = cells_keys.len() as f32;
        if n <= 1.0 {
            return;
        }
        let total: f32 = cells_keys
            .iter()
            .filter(|k| **k != new_key)
            .filter_map(|k| before.get(k))
            .sum();
        let mut want = HashMap::with_capacity(cells_keys.len());
        for key in cells_keys {
            let v = if key == new_key {
                1.0 / n
            } else {
                before
                    .get(&key)
                    .map_or(1.0 / n, |s| s / total.max(f32::EPSILON) * (n - 1.0) / n)
            };
            want.insert(key, v);
        }
        if let Some(node) = self.root.as_mut().and_then(|r| r.find_split_mut(top_id)) {
            set_shares(node, axis, &want);
        }
    }

    /// Proportional split insertion (`1/n` share for the new cell).
    pub fn add_split(
        &mut self,
        slot_id: impl Into<String>,
        target: Option<&str>,
        dir: Direction,
    ) -> Result<(), BentoError> {
        let slot_id = slot_id.into();
        self.ensure_slot_available(&slot_id)?;
        if self.root.is_none() {
            if let Some(t) = target {
                return Err(BentoError::UnknownSlot(t.to_owned()));
            }
            self.root = Some(FreeformNode::Leaf {
                slot_id: slot_id.clone(),
            });
            self.focus_front(&slot_id);
            return Ok(());
        }
        let fallback = self.slots().pop();
        let target_slot = target
            .or_else(|| self.focused())
            .or(fallback.as_deref())
            .ok_or_else(|| BentoError::UnknownSlot(String::new()))?
            .to_owned();
        if !self.contains(&target_slot) {
            return Err(BentoError::UnknownSlot(target_slot));
        }
        let (_, before) = self.shares_before_wrap(&target_slot, dir.axis());
        let split_id = self.alloc_id();
        if let Some(leaf) = self
            .root
            .as_mut()
            .and_then(|r| r.find_leaf_mut(&target_slot))
        {
            leaf.split_with(slot_id.clone(), dir, split_id);
        }
        self.proportion_new_cell(&slot_id, dir.axis(), &before);
        self.focus_front(&slot_id);
        Ok(())
    }

    /// Proportional close: frees `slot_id`'s extent to remaining chain cells.
    pub fn close_slot(&mut self, slot_id: &str) -> Result<(), BentoError> {
        if self.ephemeral.as_deref() == Some(slot_id) {
            self.ephemeral = None;
            return Ok(());
        }
        if matches!(&self.root, Some(FreeformNode::Leaf { slot_id: s }) if s == slot_id) {
            return Err(BentoError::LastSlot(slot_id.to_owned()));
        }
        let plan = self.parent_split(slot_id).and_then(|p| {
            let root = self.root.as_ref()?;
            let FreeformNode::Split { axis, .. } = find_split(root, p)? else {
                return None;
            };
            let top = self.chain_top_for_split(p, *axis)?;
            if top != p {
                let mut m = self.chain_shares(top, *axis);
                m.remove(&format!("L:{slot_id}"));
                return Some((top, *axis, m));
            }
            None
        });
        let removed = self
            .root
            .as_mut()
            .is_some_and(|r| r.remove_descendant(slot_id));
        if !removed {
            return Err(BentoError::UnknownSlot(slot_id.to_owned()));
        }
        if let Some((top, axis, shares)) = plan
            && let Some(node) = self.root.as_mut().and_then(|r| r.find_split_mut(top))
        {
            set_shares(node, axis, &shares);
        }
        self.focus_stack.retain(|s| s != slot_id);
        if self.magnified.as_deref() == Some(slot_id) {
            self.magnified = None;
        }
        if self.focus_stack.is_empty()
            && let Some(first) = self.slots().into_iter().next()
        {
            self.focus_front(&first);
        }
        Ok(())
    }

    /// WaveTerm-style grid placement: fills up to 5 top-level columns before
    /// adding a row under the shortest column (rightmost on ties).
    pub fn place(&mut self, slot_id: impl Into<String>) -> Result<(), BentoError> {
        let slot_id = slot_id.into();
        self.ensure_slot_available(&slot_id)?;
        if self.root.is_none() {
            return self.add_split(slot_id, None, Direction::Right);
        }
        let root = self.root.as_ref().expect("checked root");
        let mut columns: Vec<(NodeKey<'_>, &FreeformNode)> = Vec::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            match node {
                FreeformNode::Split {
                    axis: Axis::Horizontal,
                    first,
                    second,
                    ..
                } => {
                    stack.push(second);
                    stack.push(first);
                }
                _ => columns.push((node_key(node), node)),
            }
        }
        let (target_slot, dir) = if columns.len() < PLACE_MAX_COLUMNS {
            let last_key = columns.last().expect("column").0;
            let pick = match last_key {
                NodeKey::Leaf(s) => TargetNode::Leaf(s.to_owned()),
                NodeKey::Split(id) => TargetNode::Split(id),
            };
            (pick, Direction::Right)
        } else {
            let (_, pick_node) = columns
                .iter()
                .rev()
                .min_by_key(|(_, n)| count_cells_along(n, Axis::Vertical))
                .expect("at least one column");
            let pick = match node_key(pick_node) {
                NodeKey::Leaf(s) => TargetNode::Leaf(s.to_owned()),
                NodeKey::Split(id) => TargetNode::Split(id),
            };
            (pick, Direction::Down)
        };
        let split_id = self.alloc_id();
        let before = match &target_slot {
            TargetNode::Leaf(s) => self.shares_before_wrap(s, dir.axis()).1,
            TargetNode::Split(id) => {
                let mut m = HashMap::new();
                if let Some(top_id) = self.chain_top_for_split(*id, dir.axis()) {
                    m = self.chain_shares(top_id, dir.axis());
                }
                m
            }
        };
        let node = match (&target_slot, self.root.as_mut()) {
            (TargetNode::Leaf(s), Some(r)) => r.find_leaf_mut(s),
            (TargetNode::Split(id), Some(r)) => r.find_split_mut(*id),
            (_, None) => None,
        }
        .ok_or_else(|| BentoError::Invalid("place target missing".into()))?;
        node.split_with(slot_id.clone(), dir, split_id);
        self.proportion_new_cell(&slot_id, dir.axis(), &before);
        self.focus_front(&slot_id);
        Ok(())
    }

    /// Wrap the entire root tree with a new outer split on side `dir`.
    pub fn add_root(
        &mut self,
        slot_id: impl Into<String>,
        dir: Direction,
    ) -> Result<(), BentoError> {
        let slot_id = slot_id.into();
        self.ensure_slot_available(&slot_id)?;
        let Some(root) = self.root.as_ref() else {
            self.root = Some(FreeformNode::Leaf {
                slot_id: slot_id.clone(),
            });
            self.focus_front(&slot_id);
            return Ok(());
        };
        let mut before = HashMap::new();
        collect_shares(root, dir.axis(), 1.0, &mut before);
        let split_id = self.alloc_id();
        if let Some(root_mut) = self.root.as_mut() {
            root_mut.split_with(slot_id.clone(), dir, split_id);
        }
        self.proportion_new_cell(&slot_id, dir.axis(), &before);
        self.focus_front(&slot_id);
        Ok(())
    }

    /// Replace the tree atomically with a balanced `rows × cols` bento grid.
    pub fn tile_grid(&mut self, slots: &[String], rows: u8, cols: u8) -> Result<(), BentoError> {
        if rows == 0 || cols == 0 {
            return Err(BentoError::Invalid(format!(
                "grid dimensions {rows}x{cols} must be >= 1"
            )));
        }
        if slots.is_empty() {
            return Err(BentoError::Invalid(
                "grid requires at least one slot".into(),
            ));
        }
        let cap = usize::from(rows) * usize::from(cols);
        if slots.len() > cap {
            return Err(BentoError::Invalid(format!(
                "{} slots exceed {rows}x{cols} grid capacity ({cap})",
                slots.len()
            )));
        }
        if slots.len() > MAX_FREEFORM_NODES {
            return Err(BentoError::MaxNodesExceeded(MAX_FREEFORM_NODES));
        }
        let mut seen = HashSet::with_capacity(slots.len());
        for s in slots {
            if s.is_empty() {
                return Err(BentoError::EmptySlotId);
            }
            if !seen.insert(s.as_str()) || self.ephemeral.as_deref() == Some(s.as_str()) {
                return Err(BentoError::DuplicateSlot(s.clone()));
            }
        }
        let cols_n = usize::from(cols);
        let mut row_nodes = Vec::with_capacity(slots.len().div_ceil(cols_n));
        let mut next_id = self.next_node_id;
        let mut alloc = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        for chunk in slots.chunks(cols_n) {
            let leaves = chunk
                .iter()
                .map(|s| FreeformNode::Leaf { slot_id: s.clone() })
                .collect();
            row_nodes.push(balanced_chain(leaves, Axis::Horizontal, &mut alloc));
        }
        let root = balanced_chain(row_nodes, Axis::Vertical, &mut alloc);
        self.next_node_id = next_id;
        self.root = Some(root);
        self.focus_stack.retain(|s| seen.contains(s.as_str()));
        if self.focus_stack.is_empty() {
            self.focus_stack.push(slots[0].clone());
        }
        if self.magnified.as_deref().is_some_and(|m| !seen.contains(m)) {
            self.magnified = None;
        }
        Ok(())
    }

    /// Balance the same-axis chain containing `split_id`, or every chain when `None`.
    pub fn balance(&mut self, split_id: Option<NodeId>) -> Result<(), BentoError> {
        let Some(root) = self.root.as_mut() else {
            return match split_id {
                Some(id) => Err(BentoError::UnknownNode(id)),
                None => Ok(()),
            };
        };
        let Some(id) = split_id else {
            balance_subtree(root, None);
            return Ok(());
        };
        let (top_id, axis) = {
            let path = path_to_split(root, id).ok_or(BentoError::UnknownNode(id))?;
            let FreeformNode::Split { axis, .. } = path[path.len() - 1] else {
                return Err(BentoError::UnknownNode(id));
            };
            let mut top = id;
            for n in path.iter().rev().skip(1) {
                match n {
                    FreeformNode::Split {
                        id: nid, axis: a, ..
                    } if a == axis => top = *nid,
                    _ => break,
                }
            }
            (top, *axis)
        };
        if let Some(node) = root.find_split_mut(top_id) {
            balance_subtree(node, Some(axis));
        }
        Ok(())
    }

    /// Update a split node's ratio (rejects NaN/Inf, clamps to `MIN_RATIO..=MAX_RATIO`).
    pub fn set_ratio(&mut self, split_id: NodeId, ratio: f32) -> Result<(), BentoError> {
        if !ratio.is_finite() {
            return Err(BentoError::InvalidRatio(ratio));
        }
        let node = self
            .root
            .as_mut()
            .and_then(|r| r.find_split_mut(split_id))
            .ok_or(BentoError::UnknownNode(split_id))?;
        if let FreeformNode::Split { ratio: r, .. } = node {
            *r = ratio.clamp(MIN_RATIO, MAX_RATIO);
        }
        Ok(())
    }

    /// Exchange two leaf slots in place.
    pub fn swap(&mut self, a: &str, b: &str) -> Result<(), BentoError> {
        if a == b {
            if self.contains(a) {
                return Ok(());
            }
            return Err(BentoError::UnknownSlot(a.to_owned()));
        }
        if !self.contains(a) {
            return Err(BentoError::UnknownSlot(a.to_owned()));
        }
        if !self.contains(b) {
            return Err(BentoError::UnknownSlot(b.to_owned()));
        }
        if let Some(root) = self.root.as_mut() {
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                match node {
                    FreeformNode::Leaf { slot_id } if slot_id == a => {
                        *slot_id = b.to_owned();
                    }
                    FreeformNode::Leaf { slot_id } if slot_id == b => {
                        *slot_id = a.to_owned();
                    }
                    FreeformNode::Split { first, second, .. } => {
                        stack.push(second);
                        stack.push(first);
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Compute pane rectangles inside `bounds` with gutter `gap`.
    pub fn compute_rects(&self, bounds: Rect, gap: f32) -> Vec<(String, Rect)> {
        let mut out = Vec::new();
        if let Some(m) = self.magnified.as_deref()
            && self.contains(m)
        {
            out.push((m.to_owned(), bounds));
        } else if let Some(root) = &self.root {
            let counts = precompute_cells(root);
            let mut stack = vec![(root, bounds)];
            while let Some((node, r)) = stack.pop() {
                match node {
                    FreeformNode::Leaf { slot_id } => out.push((slot_id.clone(), r)),
                    FreeformNode::Split { first, second, .. } => {
                        if let Some((a, b)) = split_node_cached(node, r, gap, &counts) {
                            stack.push((second, b));
                            stack.push((first, a));
                        }
                    }
                }
            }
        }
        if let Some(eph) = &self.ephemeral {
            out.push((eph.clone(), bounds.centered(EPHEMERAL_SCALE)));
        }
        out
    }

    /// Every draggable divider inside `bounds` (empty while magnified).
    pub fn dividers(&self, bounds: Rect, gap: f32) -> Vec<Divider> {
        let mut out = Vec::new();
        if self.magnified.as_deref().is_some_and(|m| self.contains(m)) {
            return out;
        }
        let Some(root) = &self.root else {
            return out;
        };
        let counts = precompute_cells(root);
        let mut stack = vec![(root, bounds)];
        while let Some((node, rect)) = stack.pop() {
            if let FreeformNode::Split {
                id,
                axis,
                first,
                second,
                ..
            } = node
                && let Some((a, b)) = split_node_cached(node, rect, gap, &counts)
            {
                let gutter = match axis {
                    Axis::Horizontal => Rect::new(a.x + a.w, rect.y, b.x - (a.x + a.w), rect.h),
                    Axis::Vertical => Rect::new(rect.x, a.y + a.h, rect.w, b.y - (a.y + a.h)),
                };
                out.push(Divider {
                    node: *id,
                    axis: *axis,
                    gutter,
                    span: rect,
                });
                stack.push((second, b));
                stack.push((first, a));
            }
        }
        out
    }

    /// Ratio that places `split_id`'s gutter center at pointer position `pos`.
    pub fn ratio_at(
        &self,
        split_id: NodeId,
        pos: f32,
        bounds: Rect,
        gap: f32,
        min: (f32, f32),
    ) -> Option<f32> {
        let root = self.root.as_ref()?;
        let span = rect_of_split(root, bounds, gap, split_id)?;
        let FreeformNode::Split {
            axis,
            first,
            second,
            ..
        } = find_split(root, split_id)?
        else {
            return None;
        };
        let (start, extent) = along(span, *axis);
        let (a, b) = (cells(first, *axis) as f32, cells(second, *axis) as f32);
        let avail = extent - gap.min(extent);
        let inner = (a + b - 2.0) * gap;
        let (content, lead) = if avail > inner && avail > 0.0 {
            (avail - inner, (a - 1.0) * gap)
        } else {
            (avail.max(f32::EPSILON), 0.0)
        };
        let raw = (pos - start - gap / 2.0 - lead) / content;
        let lo = ((min_extent(first, *axis, min, gap) - lead) / content).max(MIN_RATIO);
        let hi = (1.0 - (min_extent(second, *axis, min, gap) - (b - 1.0) * gap) / content)
            .min(MAX_RATIO);
        let r = if lo <= hi {
            raw.clamp(lo, hi)
        } else {
            raw.clamp(MIN_RATIO, MAX_RATIO)
        };
        r.is_finite().then_some(r)
    }

    /// Ascending `k/n` equal-partition snap lines for dragging `split_id`.
    pub fn snap_lines(&self, split_id: NodeId, bounds: Rect, gap: f32) -> Vec<f32> {
        let Some(root) = self.root.as_ref() else {
            return Vec::new();
        };
        let Some(path) = path_to_split(root, split_id) else {
            return Vec::new();
        };
        let Some(FreeformNode::Split { axis, .. }) = path.last().copied() else {
            return Vec::new();
        };
        let axis = *axis;
        let mut top_id = split_id;
        for n in path.iter().rev().skip(1) {
            match n {
                FreeformNode::Split { id, axis: a, .. } if *a == axis => top_id = *id,
                _ => break,
            }
        }
        let Some(top_node) = find_split(root, top_id) else {
            return Vec::new();
        };
        let (Some(chain), Some(span)) = (
            rect_of_split(root, bounds, gap, top_id),
            rect_of_split(root, bounds, gap, split_id),
        ) else {
            return Vec::new();
        };
        let (c0, ce) = along(chain, axis);
        let (s0, se) = along(span, axis);
        let n = cells(top_node, axis);
        let mut lines: Vec<f32> = (1..n)
            .map(|k| c0 + k as f32 * (ce + gap) / n as f32 - gap / 2.0)
            .filter(|p| *p > s0 + gap && *p < s0 + se - gap)
            .collect();
        lines.push(s0 + se / 2.0);
        lines.sort_by(f32::total_cmp);
        lines.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        lines
    }

    pub fn validate(&self) -> Result<(), BentoError> {
        let slots = match &self.root {
            Some(root) => root.validate_tree()?,
            None => HashSet::new(),
        };
        if let Some(m) = &self.magnified
            && !slots.contains(m)
        {
            return Err(BentoError::UnknownSlot(m.clone()));
        }
        if let Some(eph) = &self.ephemeral
            && slots.contains(eph)
        {
            return Err(BentoError::DuplicateSlot(eph.clone()));
        }
        Ok(())
    }

    pub fn to_spec(&self) -> FreeformLayoutSpec {
        FreeformLayoutSpec {
            root: self.root.clone(),
            magnified: self.magnified.clone(),
        }
    }

    pub fn from_spec(spec: &FreeformLayoutSpec) -> Result<Self, BentoError> {
        spec.validate()?;
        let mut root = spec.root.clone();
        let next_node_id = match root.as_mut() {
            Some(r) => assign_missing_split_ids(r),
            None => 1,
        };
        let mut focus_stack = Vec::new();
        if let Some(r) = &root {
            let mut first = None;
            r.for_each_slot(&mut |s| {
                if first.is_none() {
                    first = Some(s.to_owned());
                }
            });
            if let Some(slot) = first {
                focus_stack.push(slot);
            }
        }
        let layout = Self {
            root,
            focus_stack,
            magnified: spec.magnified.clone(),
            ephemeral: None,
            next_node_id,
        };
        layout.validate()?;
        Ok(layout)
    }
}

enum TargetNode {
    Leaf(String),
    Split(NodeId),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot_ids(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("blk-{i:02}")).collect()
    }

    #[test]
    fn bento_spec_json_round_trip_matches_v180_schema() {
        let raw = r#"{
          "schema_version": 1,
          "mode": "freeform",
          "preset": {
            "kind": "project",
            "ratios": { "left": 28, "center": 42, "right": 30 },
            "row_weights": { "gantt": 70, "execution": 30 },
            "collapsed": ["browser"],
            "slot_bindings": {
              "project_conversation": "blk-01",
              "gantt": "blk-02",
              "terminal": "blk-03"
            }
          },
          "freeform": {
            "root": {
              "kind": "split",
              "axis": "horizontal",
              "ratio": 0.5,
              "first": { "kind": "leaf", "slot_id": "blk-01" },
              "second": { "kind": "leaf", "slot_id": "blk-02" }
            },
            "magnified": null
          },
          "dashboard": {
            "filter": "attention",
            "selected_agent": "agent-01",
            "headless_suspend_vt": true
          }
        }"#;
        let spec = BentoLayoutSpec::from_json_bytes(raw.as_bytes()).expect("valid spec");
        assert_eq!(spec.schema_version, 1);
        assert_eq!(spec.mode, PageViewMode::Freeform);
        let encoded = spec.to_json_bytes().expect("encode");
        let round_trip = BentoLayoutSpec::from_json_bytes(&encoded).expect("decode");
        assert_eq!(spec, round_trip);
        let layout = FreeformLayout::from_spec(spec.freeform.as_ref().unwrap()).expect("freeform");
        assert_eq!(layout.slots(), vec!["blk-01", "blk-02"]);
    }

    #[test]
    fn fail_closed_validation_rejects_bad_inputs() {
        let wrong_version = r#"{"schema_version":2,"mode":"preset"}"#;
        assert!(matches!(
            BentoLayoutSpec::from_json_bytes(wrong_version.as_bytes()),
            Err(BentoError::SchemaVersion {
                found: 2,
                expected: 1
            })
        ));

        let unknown_field = r#"{"schema_version":1,"mode":"preset","bogus":true}"#;
        assert!(matches!(
            BentoLayoutSpec::from_json_bytes(unknown_field.as_bytes()),
            Err(BentoError::Json(_))
        ));

        let bad_preset_ratio = r#"{
          "schema_version":1,
          "mode":"preset",
          "preset":{"kind":"goal","ratios":{"left":40,"center":40,"right":40}}
        }"#;
        assert!(matches!(
            BentoLayoutSpec::from_json_bytes(bad_preset_ratio.as_bytes()),
            Err(BentoError::InvalidPresetRatios { .. })
        ));

        let mut nan_spec = BentoLayoutSpec::freeform_default(FreeformLayoutSpec {
            root: Some(FreeformNode::Split {
                id: 1,
                axis: Axis::Horizontal,
                ratio: f32::NAN,
                first: Box::new(FreeformNode::leaf("a")),
                second: Box::new(FreeformNode::leaf("b")),
            }),
            magnified: None,
        });
        assert!(matches!(
            nan_spec.validate(),
            Err(BentoError::InvalidRatio(_))
        ));
        nan_spec.freeform = Some(FreeformLayoutSpec {
            root: Some(FreeformNode::Split {
                id: 1,
                axis: Axis::Horizontal,
                ratio: f32::INFINITY,
                first: Box::new(FreeformNode::leaf("a")),
                second: Box::new(FreeformNode::leaf("b")),
            }),
            magnified: None,
        });
        assert!(matches!(
            nan_spec.to_json_bytes(),
            Err(BentoError::InvalidRatio(_))
        ));

        let huge = vec![b' '; MAX_BENTO_SPEC_BYTES + 1];
        assert!(matches!(
            BentoLayoutSpec::from_json_bytes(&huge),
            Err(BentoError::SpecTooLarge { .. })
        ));
    }

    #[test]
    fn freeform_tile_grid_balance_add_root_close_and_ephemeral() {
        let mut layout = FreeformLayout::new();
        layout.tile_grid(&slot_ids(12), 2, 6).expect("tile 2x6");
        let bounds = Rect::new(0.0, 0.0, 3440.0, 1440.0);
        let rects = layout.compute_rects(bounds, 4.0);
        assert_eq!(rects.len(), 12);
        let ws: Vec<f32> = rects.iter().map(|(_, r)| r.w).collect();
        let hs: Vec<f32> = rects.iter().map(|(_, r)| r.h).collect();
        let w_var =
            ws.iter().copied().fold(0.0f32, f32::max) - ws.iter().copied().fold(f32::MAX, f32::min);
        let h_var =
            hs.iter().copied().fold(0.0f32, f32::max) - hs.iter().copied().fold(f32::MAX, f32::min);
        assert!(w_var <= 1.0 && h_var <= 1.0);

        layout
            .add_root("footer", Direction::Down)
            .expect("add root");
        let rects2 = layout.compute_rects(bounds, 4.0);
        let footer = rects2.iter().find(|(s, _)| s == "footer").unwrap().1;
        assert!((footer.w - 3440.0).abs() <= 1.0);

        layout.set_ephemeral("peek").expect("ephemeral");
        let with_eph = layout.compute_rects(bounds, 4.0);
        assert_eq!(with_eph.last().unwrap().0, "peek");
        assert_eq!(with_eph.last().unwrap().1, bounds.centered(EPHEMERAL_SCALE));
        layout.promote_ephemeral(Direction::Right).expect("promote");
        assert!(layout.ephemeral().is_none());
        assert!(layout.contains("peek"));

        layout.toggle_magnify("peek").expect("magnify");
        assert_eq!(layout.magnified(), Some("peek"));
        assert!(layout.dividers(bounds, 4.0).is_empty());
        assert_eq!(layout.compute_rects(bounds, 4.0).len(), 1);
        layout.toggle_magnify("peek").expect("unmagnify");

        layout.close_slot("peek").expect("close");
        assert!(!layout.contains("peek"));
        layout.balance(None).expect("balance all");
        layout.validate().expect("valid");
    }

    #[test]
    fn freeform_place_dividers_ratio_and_snap() {
        let mut layout = FreeformLayout::new();
        for i in 1..=6 {
            layout.place(format!("p{i}")).expect("place");
        }
        assert_eq!(layout.slots().len(), 6);
        let bounds = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let divs = layout.dividers(bounds, 4.0);
        assert_eq!(divs.len(), 5);
        let target = divs[0].node;
        let lines = layout.snap_lines(target, bounds, 4.0);
        assert!(!lines.is_empty());
        let snapped = snap(lines[0] + 3.0, &lines, 6.0);
        assert!((snapped - lines[0]).abs() < 1e-4);
        assert_eq!(snap(10.0, &[100.0], 5.0), 10.0);
        let ratio = layout
            .ratio_at(target, lines[0], bounds, 4.0, (40.0, 20.0))
            .expect("ratio");
        layout.set_ratio(target, ratio).expect("set ratio");
        assert!((MIN_RATIO..=MAX_RATIO).contains(&ratio));
        assert!(matches!(
            layout.set_ratio(target, f32::NAN),
            Err(BentoError::InvalidRatio(_))
        ));
    }

    #[test]
    fn optimize_grid_matches_zenterm_canonical_plans() {
        let cell = (7.8, 16.0);
        let ultra = optimize_grid_dims(12, (3440.0, 1440.0), cell, GridOptions::default());
        assert_eq!((ultra.rows, ultra.cols), (2, 6));
        assert!(ultra.meets_minimums);
        let fhd = optimize_grid_dims(12, (1920.0, 1080.0), cell, GridOptions::default());
        assert_eq!((fhd.rows, fhd.cols), (3, 4));
        assert!(fhd.meets_minimums);
    }

    #[test]
    fn zero_restart_mode_switching_preserves_slots_and_overflow() {
        let mut layout = FreeformLayout::new();
        layout.tile_grid(&slot_ids(5), 1, 5).expect("5 blocks");
        let saved_freeform = layout.to_spec();
        let mut spec = BentoLayoutSpec::freeform_default(saved_freeform.clone());
        let preset_slots = ["project_conversation", "gantt", "terminal"];
        let mapping = spec.switch_mode(
            PageViewMode::Preset,
            Some(PresetKind::Project),
            &preset_slots,
        );
        assert_eq!(spec.mode, PageViewMode::Preset);
        assert_eq!(mapping.bound.len(), 3);
        assert_eq!(mapping.overflow, vec!["blk-04", "blk-05"]);

        spec.switch_mode(PageViewMode::Dashboard, None, &preset_slots);
        assert_eq!(spec.mode, PageViewMode::Dashboard);
        assert!(spec.dashboard.as_ref().unwrap().headless_suspend_vt);

        spec.switch_mode(PageViewMode::Freeform, None, &preset_slots);
        assert_eq!(spec.mode, PageViewMode::Freeform);
        assert_eq!(spec.freeform, Some(saved_freeform));
        assert_eq!(spec.preset.as_ref().unwrap().slot_bindings.len(), 3);
    }

    #[test]
    fn defaults_and_slot_validation_match_zenterm_parity() {
        assert_eq!(
            PresetRatios::default(),
            PresetRatios {
                left: 30,
                center: 45,
                right: 25
            }
        );
        assert_eq!(PageViewMode::default(), PageViewMode::Freeform);

        let bad_collapsed = r#"{
          "schema_version": 1,
          "mode": "preset",
          "preset": { "kind": "project", "collapsed": ["nonexistent_slot"] }
        }"#;
        assert!(matches!(
            BentoLayoutSpec::from_json_bytes(bad_collapsed.as_bytes()),
            Err(BentoError::UnknownSlot(ref s)) if s == "nonexistent_slot"
        ));

        let bad_binding = r#"{
          "schema_version": 1,
          "mode": "preset",
          "preset": { "kind": "review", "slot_bindings": { "gantt": "blk-01" } }
        }"#;
        assert!(matches!(
            BentoLayoutSpec::from_json_bytes(bad_binding.as_bytes()),
            Err(BentoError::UnknownSlot(ref s)) if s == "gantt"
        ));
    }
}
