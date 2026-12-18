//! Dual BentoBox Ratatui renderer and interactive controller (`ZPT-002`).
//!
//! Renders and controls both layout modes over the shared `BentoLayoutSpec` v1
//! schema (`crate::synergy::bento`):
//! - **Freeform BentoBox**: arbitrary binary split trees (`FreeformLayout`),
//!   recursive rounded/heavy focus borders, dimmed inactive titles, pane
//!   `Magnify`/zoom, centered `70%` ephemeral overlay with scrim, keyboard
//!   divider resize, and mouse divider drag with `k/n` ratio snap (`Alt` to
//!   bypass) plus a live dimension tooltip (`WxH | WxH (XX%)`).
//! - **Preset Auto-Format BentoBox**: all five named presets (`Project`,
//!   `Goal`, `Learn`, `Review`, `Session`) across `Narrow`/`Compact`/`Standard`
//!   /`Wide` breakpoints via `crate::layout::LayoutModel`, parking unmapped or
//!   breakpoint-hidden live slots in a compact bottom **Overflow Dock**.
//!
//! Mode switching (`Freeform <-> Preset <-> Dashboard`) is strictly
//! zero-restart: every registered live slot record and inactive mode spec is
//! preserved intact. All styling resolves exclusively through [`TuiTheme`].

use std::collections::{BTreeMap, BTreeSet};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::StatefulWidget;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::layout::{
    Breakpoint, ColumnRatios, FocusDirection, LayoutModel, LayoutPreset, PaneCapabilities, PaneId,
    TabId, Visibility,
};
use crate::synergy::bento::{
    Axis, BentoError, BentoLayoutSpec, DashboardLayoutSpec, Direction, EPHEMERAL_SCALE,
    FreeformLayout, FreeformNode, GridOptions, GridPlan, MAX_RATIO, MIN_RATIO, NodeId,
    PageViewMode, PresetKind, PresetLayoutSpec, PresetMapping, Rect as BentoRect,
    map_blocks_to_preset, optimize_grid_dims, snap,
};
use crate::synergy::tokens::ColorDepth;
use crate::tui::chrome::truncate_end_width;
use crate::tui::theme::{BadgeKind, StatusTone, TuiTheme};

/// Default cell gap between sibling Freeform panes so dividers render cleanly.
pub const DEFAULT_FREEFORM_GAP: f32 = 1.0;
/// Default minimum pane cell dimensions `(cols, rows)` enforced during drag.
pub const DEFAULT_MIN_PANE_CELLS: (f32, f32) = (8.0, 4.0);
/// Default snap distance in terminal cells for `k/n` divider snapping.
pub const DEFAULT_SNAP_THRESHOLD_CELLS: f32 = 1.5;
/// Default keyboard step applied to a Freeform split ratio.
pub const DEFAULT_RESIZE_STEP: f32 = 0.05;
/// Default logical cell pixel size used by `optimize` when none is supplied.
pub const DEFAULT_CELL_PX: (f32, f32) = (7.8, 16.0);

/// Metadata and fallback body content for a single live BentoBox slot.
///
/// The controller never terminates or replaces these records when switching
/// modes, magnifying a pane, or parking extras inside the Preset Overflow Dock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BentoSlotRecord {
    pub id: String,
    pub title: String,
    pub kind_label: Option<String>,
    pub status: StatusTone,
    pub accent_index: Option<usize>,
    pub badge: Option<String>,
    pub lines: Vec<String>,
    pub alive: bool,
    pub generation: u64,
}

impl BentoSlotRecord {
    /// Construct a live slot record with default idle tone and generation `1`.
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            kind_label: None,
            status: StatusTone::Idle,
            accent_index: None,
            badge: None,
            lines: Vec::new(),
            alive: true,
            generation: 1,
        }
    }

    pub fn with_kind(mut self, kind: impl Into<String>) -> Self {
        self.kind_label = Some(kind.into());
        self
    }

    pub fn with_status(mut self, status: StatusTone) -> Self {
        self.status = status;
        self
    }

    pub fn with_accent(mut self, accent_index: usize) -> Self {
        self.accent_index = Some(accent_index);
        self
    }

    pub fn with_badge(mut self, badge: impl Into<String>) -> Self {
        self.badge = Some(badge.into());
        self
    }

    pub fn with_lines<I, S>(mut self, lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.lines = lines.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_generation(mut self, generation: u64) -> Self {
        self.generation = generation;
        self
    }

    pub fn with_alive(mut self, alive: bool) -> Self {
        self.alive = alive;
        self
    }
}

/// Ordered preset slot names for `kind`, delegated to `crate::layout`.
pub fn preset_slot_names(kind: PresetKind) -> Vec<&'static str> {
    LayoutPreset::for_tab(TabId::from_preset_kind(kind)).slot_names()
}

/// Build a [`LayoutModel`] synchronized with `preset`, `capabilities`, and optional focus.
fn build_preset_model(
    preset: &PresetLayoutSpec,
    capabilities: PaneCapabilities,
    focused: Option<PaneId>,
) -> LayoutModel {
    let tab = TabId::from_preset_kind(preset.kind);
    let valid_panes: BTreeMap<&'static str, PaneId> = LayoutPreset::for_tab(tab)
        .panes
        .into_iter()
        .map(|spec| (spec.id.as_str(), spec.id))
        .collect();
    let mut model = LayoutModel::new(tab).with_capabilities(capabilities);
    model.set_ratios(ColumnRatios::from_preset_ratios(preset.ratios));
    if valid_panes.contains_key(PaneId::Gantt.as_str()) {
        model
            .row_weights
            .insert(PaneId::Gantt, preset.row_weights.gantt.clamp(1, 1000));
    }
    if valid_panes.contains_key(PaneId::Execution.as_str()) {
        model.row_weights.insert(
            PaneId::Execution,
            preset.row_weights.execution.clamp(1, 1000),
        );
    }
    for name in &preset.collapsed {
        if let Some(&pane_id) = valid_panes.get(name.as_str()) {
            model.collapsed.insert(pane_id);
        }
    }
    if let Some(pane) = focused.filter(|p| valid_panes.values().any(|v| v == p)) {
        model.set_focused(Some(pane));
    }
    model
}

/// Compute responsive terminal-cell rectangles for a `PresetLayoutSpec` inside `area`,
/// reusing `crate::layout::LayoutModel::compute` for all breakpoint rules.
pub fn compute_preset_rects(
    preset: &PresetLayoutSpec,
    area: Rect,
    capabilities: PaneCapabilities,
    focused: Option<PaneId>,
) -> (Breakpoint, Vec<(String, Rect, Visibility)>) {
    let model = build_preset_model(preset, capabilities, focused);
    let snapshot = model.compute(area.width, area.height);
    let panes = snapshot
        .panes
        .into_iter()
        .map(|pane| {
            let rect = if pane.visibility == Visibility::Visible && !pane.rect.is_empty() {
                Rect::new(
                    area.x.saturating_add(pane.rect.x),
                    area.y.saturating_add(pane.rect.y),
                    pane.rect.width,
                    pane.rect.height,
                )
            } else {
                Rect::default()
            };
            (pane.id.as_str().to_owned(), rect, pane.visibility)
        })
        .collect();
    (snapshot.breakpoint, panes)
}

/// Hit-test target for a draggable Freeform divider gutter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DividerHit {
    pub node: NodeId,
    pub axis: Axis,
    pub gutter: Rect,
    pub logical_gutter: BentoRect,
    pub span: BentoRect,
}

impl DividerHit {
    pub const fn contains(&self, col: u16, row: u16) -> bool {
        col >= self.gutter.x
            && col < self.gutter.x.saturating_add(self.gutter.width)
            && row >= self.gutter.y
            && row < self.gutter.y.saturating_add(self.gutter.height)
    }
}

/// Recorded geometry hitboxes from the most recently rendered BentoBox frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DividerHitMap {
    dividers: Vec<DividerHit>,
    pane_rects: Vec<(String, Rect)>,
    overflow_chips: Vec<(String, Rect)>,
    ephemeral_rect: Option<(String, Rect)>,
    content_area: Rect,
}

impl DividerHitMap {
    pub fn clear(&mut self) {
        self.dividers.clear();
        self.pane_rects.clear();
        self.overflow_chips.clear();
        self.ephemeral_rect = None;
        self.content_area = Rect::default();
    }

    pub fn dividers(&self) -> &[DividerHit] {
        &self.dividers
    }

    pub fn pane_rects(&self) -> &[(String, Rect)] {
        &self.pane_rects
    }

    pub fn overflow_chips(&self) -> &[(String, Rect)] {
        &self.overflow_chips
    }

    pub fn ephemeral_rect(&self) -> Option<(&str, Rect)> {
        self.ephemeral_rect
            .as_ref()
            .map(|(id, r)| (id.as_str(), *r))
    }

    pub const fn content_area(&self) -> Rect {
        self.content_area
    }

    pub fn hit_test_divider(&self, col: u16, row: u16) -> Option<DividerHit> {
        self.dividers
            .iter()
            .rev()
            .find(|hit| hit.contains(col, row))
            .copied()
    }

    pub fn hit_test_pane(&self, col: u16, row: u16) -> Option<&str> {
        self.pane_rects
            .iter()
            .rev()
            .find(|(_, rect)| rect_contains(*rect, col, row))
            .map(|(id, _)| id.as_str())
    }

    pub fn hit_test_overflow(&self, col: u16, row: u16) -> Option<&str> {
        self.overflow_chips
            .iter()
            .rev()
            .find(|(_, rect)| rect_contains(*rect, col, row))
            .map(|(id, _)| id.as_str())
    }

    pub fn find_divider(&self, node: NodeId) -> Option<DividerHit> {
        self.dividers.iter().find(|d| d.node == node).copied()
    }
}

/// Active divider drag state, live child dimensions, and snap status.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DividerDragState {
    pub node: NodeId,
    pub axis: Axis,
    pub start_pos: f32,
    pub current_pos: f32,
    pub current_ratio: f32,
    pub snapped_line: Option<f32>,
    pub snap_disabled: bool,
    pub button_held: bool,
    pub first_dims: (u16, u16),
    pub second_dims: (u16, u16),
    pub tooltip_anchor: (u16, u16),
}

impl DividerDragState {
    /// Compact dimension tooltip shown while actively dragging a divider.
    pub fn tooltip_text(&self) -> String {
        let pct = (self.current_ratio * 100.0).round().clamp(0.0, 100.0) as u16;
        let suffix = if self.snap_disabled {
            " free"
        } else if self.snapped_line.is_some() {
            " snap"
        } else {
            ""
        };
        format!(
            "{}x{} | {}x{} ({pct}%){suffix}",
            self.first_dims.0, self.first_dims.1, self.second_dims.0, self.second_dims.1,
        )
    }
}

/// High-level pointer interaction outcome produced by [`BentoController::handle_mouse`].
#[derive(Clone, Debug, PartialEq)]
pub enum BentoMouseOutcome {
    None,
    HoverDivider(Option<NodeId>),
    FocusPane(String),
    FocusOverflow(String),
    DragStart {
        node: NodeId,
        axis: Axis,
    },
    DragUpdate {
        node: NodeId,
        ratio: f32,
        snapped: bool,
    },
    DragEnd {
        node: NodeId,
        ratio: f32,
    },
    Cancelled,
}

/// High-level keyboard interaction outcome produced by [`BentoController::handle_key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BentoKeyOutcome {
    Ignored,
    Focused(String),
    Resized,
    Magnified(bool),
    Balanced,
    Optimized { rows: u8, cols: u8 },
    ModeSwitched(PageViewMode),
    EphemeralDismissed(String),
    DragCancelled,
}

/// Stateful controller unifying Freeform, Preset, and Dashboard BentoBox views.
#[derive(Clone, Debug)]
pub struct BentoController {
    mode: PageViewMode,
    freeform: FreeformLayout,
    preset: PresetLayoutSpec,
    dashboard: DashboardLayoutSpec,
    slots: BTreeMap<String, BentoSlotRecord>,
    ephemeral_only: Option<String>,
    last_mapping: PresetMapping,
    overflow_dock: Vec<String>,
    capabilities: PaneCapabilities,
    focused_preset_pane: Option<PaneId>,
    gap: f32,
    min_pane_cells: (f32, f32),
    snap_threshold: f32,
    unicode: bool,
    hovered_divider: Option<NodeId>,
    active_drag: Option<DividerDragState>,
    last_hits: DividerHitMap,
    last_breakpoint: Breakpoint,
    next_slot_seq: u64,
}

impl Default for BentoController {
    fn default() -> Self {
        Self::new(PageViewMode::Freeform, PresetKind::Project)
    }
}

impl BentoController {
    /// Construct an empty controller in `mode` with `preset_kind` defaults.
    pub fn new(mode: PageViewMode, preset_kind: PresetKind) -> Self {
        Self {
            mode,
            freeform: FreeformLayout::new(),
            preset: PresetLayoutSpec::new(preset_kind),
            dashboard: DashboardLayoutSpec::default(),
            slots: BTreeMap::new(),
            ephemeral_only: None,
            last_mapping: PresetMapping {
                bound: BTreeMap::new(),
                overflow: Vec::new(),
            },
            overflow_dock: Vec::new(),
            capabilities: PaneCapabilities {
                browser: true,
                terminal: true,
            },
            focused_preset_pane: None,
            gap: DEFAULT_FREEFORM_GAP,
            min_pane_cells: DEFAULT_MIN_PANE_CELLS,
            snap_threshold: DEFAULT_SNAP_THRESHOLD_CELLS,
            unicode: true,
            hovered_divider: None,
            active_drag: None,
            last_hits: DividerHitMap::default(),
            last_breakpoint: Breakpoint::Standard,
            next_slot_seq: 1,
        }
    }

    /// Hydrate a controller from a validated [`BentoLayoutSpec`] v1 document.
    pub fn from_spec(spec: &BentoLayoutSpec) -> Result<Self, BentoError> {
        spec.validate()?;
        let preset = spec
            .preset
            .clone()
            .unwrap_or_else(|| PresetLayoutSpec::new(PresetKind::Project));
        let freeform = match spec.freeform.as_ref() {
            Some(ff) => FreeformLayout::from_spec(ff)?,
            None => FreeformLayout::new(),
        };
        let dashboard = spec.dashboard.clone().unwrap_or_default();
        let mut ctrl = Self::new(spec.mode, preset.kind);
        ctrl.preset = preset;
        ctrl.freeform = freeform;
        ctrl.dashboard = dashboard;
        for slot_id in ctrl.freeform.slots() {
            ctrl.ensure_record(&slot_id);
        }
        let bound_blocks: Vec<String> = ctrl.preset.slot_bindings.values().cloned().collect();
        for block_id in bound_blocks {
            ctrl.ensure_record(&block_id);
        }
        if ctrl.mode == PageViewMode::Preset {
            ctrl.recompute_preset_mapping();
        }
        Ok(ctrl)
    }

    /// Export the current state as a validated [`BentoLayoutSpec`] v1 document.
    pub fn to_spec(&self) -> Result<BentoLayoutSpec, BentoError> {
        let spec = BentoLayoutSpec {
            schema_version: crate::synergy::bento::BENTO_SCHEMA_VERSION,
            mode: self.mode,
            preset: Some(self.preset.clone()),
            freeform: Some(self.freeform.to_spec()),
            dashboard: Some(self.dashboard.clone()),
        };
        spec.validate()?;
        Ok(spec)
    }

    pub const fn mode(&self) -> PageViewMode {
        self.mode
    }

    pub const fn preset_kind(&self) -> PresetKind {
        self.preset.kind
    }

    pub const fn preset_spec(&self) -> &PresetLayoutSpec {
        &self.preset
    }

    pub const fn freeform(&self) -> &FreeformLayout {
        &self.freeform
    }

    pub const fn dashboard_spec(&self) -> &DashboardLayoutSpec {
        &self.dashboard
    }

    pub const fn capabilities(&self) -> PaneCapabilities {
        self.capabilities
    }

    pub fn set_capabilities(&mut self, capabilities: PaneCapabilities) {
        self.capabilities = capabilities;
    }

    pub fn set_gap(&mut self, gap: f32) {
        if gap.is_finite() && gap >= 0.0 {
            self.gap = gap;
        }
    }

    pub const fn gap(&self) -> f32 {
        self.gap
    }

    pub fn set_min_pane_cells(&mut self, min_cols: f32, min_rows: f32) {
        if min_cols.is_finite() && min_rows.is_finite() {
            self.min_pane_cells = (min_cols.max(2.0), min_rows.max(2.0));
        }
    }

    pub fn set_snap_threshold(&mut self, threshold: f32) {
        if threshold.is_finite() && threshold >= 0.0 {
            self.snap_threshold = threshold;
        }
    }

    pub fn set_unicode(&mut self, unicode: bool) {
        self.unicode = unicode;
    }

    pub const fn unicode(&self) -> bool {
        self.unicode
    }

    pub const fn active_drag(&self) -> Option<&DividerDragState> {
        self.active_drag.as_ref()
    }

    pub const fn hovered_divider(&self) -> Option<NodeId> {
        self.hovered_divider
    }

    pub const fn last_hits(&self) -> &DividerHitMap {
        &self.last_hits
    }

    pub const fn last_mapping(&self) -> &PresetMapping {
        &self.last_mapping
    }

    pub fn overflow_dock(&self) -> &[String] {
        &self.overflow_dock
    }

    pub const fn last_breakpoint(&self) -> Breakpoint {
        self.last_breakpoint
    }

    pub fn slot(&self, id: &str) -> Option<&BentoSlotRecord> {
        self.slots.get(id)
    }

    pub fn slot_mut(&mut self, id: &str) -> Option<&mut BentoSlotRecord> {
        self.slots.get_mut(id)
    }

    pub const fn slots(&self) -> &BTreeMap<String, BentoSlotRecord> {
        &self.slots
    }

    /// Return all active live slot IDs in deterministic order without duplicates.
    pub fn live_slot_ids(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.slots.len());
        let mut seen = BTreeSet::new();
        for id in self.freeform.slots() {
            if self.slots.contains_key(&id) && seen.insert(id.clone()) {
                out.push(id);
            }
        }
        for id in self.slots.keys() {
            if self.ephemeral_only.as_deref() == Some(id.as_str()) {
                continue;
            }
            if seen.insert(id.clone()) {
                out.push(id.clone());
            }
        }
        out
    }

    /// Insert or update a live slot record. Existing records keep their state unless overwritten.
    pub fn register_slot(&mut self, record: BentoSlotRecord) {
        self.slots.insert(record.id.clone(), record);
    }

    /// Return the currently focused slot ID in the active mode.
    pub fn focused_slot(&self) -> Option<String> {
        match self.mode {
            PageViewMode::Freeform => self.freeform.focused().map(str::to_owned),
            PageViewMode::Preset => self.focused_preset_pane.map(|pane| {
                self.last_mapping
                    .bound
                    .get(pane.as_str())
                    .cloned()
                    .unwrap_or_else(|| pane.as_str().to_owned())
            }),
            PageViewMode::Dashboard => self.dashboard.selected_agent.clone(),
        }
    }

    /// Switch preset kind in place without dropping or restarting live slots.
    pub fn set_preset_kind(&mut self, kind: PresetKind) -> PresetMapping {
        self.preset.kind = kind;
        self.focused_preset_pane = None;
        self.recompute_preset_mapping()
    }

    /// Toggle collapse state for a preset pane slot.
    pub fn toggle_preset_collapsed(&mut self, pane_id: PaneId) -> bool {
        let name = pane_id.as_str().to_owned();
        if let Some(idx) = self.preset.collapsed.iter().position(|c| c == &name) {
            self.preset.collapsed.remove(idx);
            false
        } else {
            self.preset.collapsed.push(name);
            true
        }
    }

    /// Zero-restart switch across `Freeform`, `Preset`, and `Dashboard`.
    ///
    /// Preserves every registered [`BentoSlotRecord`], the complete Freeform
    /// split tree/ratios, preset ratios/row weights/bindings, and dashboard
    /// settings intact.
    pub fn switch_mode(&mut self, next: PageViewMode) -> PresetMapping {
        self.cancel_drag();
        self.hovered_divider = None;
        if next == self.mode {
            return self.last_mapping.clone();
        }
        match next {
            PageViewMode::Preset => {
                self.mode = PageViewMode::Preset;
                self.recompute_preset_mapping()
            }
            PageViewMode::Freeform => {
                self.mode = PageViewMode::Freeform;
                if self.freeform.root().is_none() {
                    let ids = self.live_slot_ids();
                    if !ids.is_empty() {
                        let cols = ids.len().clamp(1, 5) as u8;
                        let rows = ids.len().div_ceil(usize::from(cols)).max(1) as u8;
                        let _ = self.freeform.tile_grid(&ids, rows, cols);
                    }
                }
                PresetMapping {
                    bound: self.preset.slot_bindings.clone(),
                    overflow: Vec::new(),
                }
            }
            PageViewMode::Dashboard => {
                self.mode = PageViewMode::Dashboard;
                PresetMapping {
                    bound: BTreeMap::new(),
                    overflow: Vec::new(),
                }
            }
        }
    }

    /// Re-run `map_blocks_to_preset` against all live slots while preserving valid bindings.
    pub fn recompute_preset_mapping(&mut self) -> PresetMapping {
        let slots = self.live_slot_ids();
        let preset_slots = preset_slot_names(self.preset.kind);
        let mapping = map_blocks_to_preset(&slots, &preset_slots, &self.preset.slot_bindings);
        self.preset.slot_bindings = mapping.bound.clone();
        self.last_mapping = mapping.clone();
        self.overflow_dock = mapping.overflow.clone();
        mapping
    }

    /// Split the focused Freeform pane horizontally (`Right`).
    pub fn split_h(&mut self, slot_id: impl Into<String>) -> Result<String, BentoError> {
        self.split_dir(slot_id, Direction::Right)
    }

    /// Split the focused Freeform pane vertically (`Down`).
    pub fn split_v(&mut self, slot_id: impl Into<String>) -> Result<String, BentoError> {
        self.split_dir(slot_id, Direction::Down)
    }

    /// Split the focused Freeform pane toward `dir`, auto-creating a slot record if missing.
    pub fn split_dir(
        &mut self,
        slot_id: impl Into<String>,
        dir: Direction,
    ) -> Result<String, BentoError> {
        let id = slot_id.into();
        self.freeform.add_split(id.clone(), None, dir)?;
        self.ensure_record(&id);
        Ok(id)
    }

    /// Close the currently focused Freeform leaf (never closes the last remaining pane).
    pub fn close_focused(&mut self) -> Result<String, BentoError> {
        let target = self
            .freeform
            .focused()
            .map(str::to_owned)
            .ok_or_else(|| BentoError::UnknownSlot(String::new()))?;
        self.freeform.close_slot(&target)?;
        self.slots.remove(&target);
        if self.ephemeral_only.as_deref() == Some(target.as_str()) {
            self.ephemeral_only = None;
        }
        self.cancel_drag();
        Ok(target)
    }

    /// Place a new slot using WaveTerm-style `FreeformLayout::place`.
    pub fn place(&mut self, slot_id: impl Into<String>) -> Result<String, BentoError> {
        let id = slot_id.into();
        self.freeform.place(id.clone())?;
        self.ensure_record(&id);
        Ok(id)
    }

    /// Balance one split chain or every split chain in the Freeform tree.
    pub fn balance(&mut self, split_id: Option<NodeId>) -> Result<(), BentoError> {
        self.freeform.balance(split_id)
    }

    /// Wrap the entire Freeform root tree with `slot_id` on side `dir`.
    pub fn add_root(
        &mut self,
        slot_id: impl Into<String>,
        dir: Direction,
    ) -> Result<String, BentoError> {
        let id = slot_id.into();
        self.freeform.add_root(id.clone(), dir)?;
        self.ensure_record(&id);
        Ok(id)
    }

    /// Re-tile currently live slots into a balanced `rows × cols` Freeform grid.
    pub fn tile_grid(&mut self, rows: u8, cols: u8) -> Result<(), BentoError> {
        let ids = self.live_slot_ids();
        self.freeform.tile_grid(&ids, rows, cols)?;
        self.cancel_drag();
        Ok(())
    }

    /// Re-tile an explicit slice of slot IDs into a balanced `rows × cols` Freeform grid.
    pub fn tile_grid_slots(
        &mut self,
        slots: &[String],
        rows: u8,
        cols: u8,
    ) -> Result<(), BentoError> {
        self.freeform.tile_grid(slots, rows, cols)?;
        for id in slots {
            self.ensure_record(id);
        }
        self.cancel_drag();
        Ok(())
    }

    /// Optimize grid dimensions via `optimize_grid_dims` and apply the resulting `tile_grid`.
    pub fn optimize(
        &mut self,
        viewport: Rect,
        cell_px: (f32, f32),
        opts: GridOptions,
    ) -> Result<GridPlan, BentoError> {
        let ids = self.live_slot_ids();
        if ids.is_empty() {
            return Err(BentoError::Invalid(
                "optimize requires at least one live slot".into(),
            ));
        }
        let px_w = f32::from(viewport.width.max(1)) * cell_px.0.max(1.0);
        let px_h = f32::from(viewport.height.max(1)) * cell_px.1.max(1.0);
        let plan = optimize_grid_dims(ids.len(), (px_w, px_h), cell_px, opts);
        self.freeform.tile_grid(&ids, plan.rows, plan.cols)?;
        self.cancel_drag();
        Ok(plan)
    }

    /// Toggle `Magnify`/zoom on the focused Freeform pane.
    pub fn toggle_magnify(&mut self) -> Result<bool, BentoError> {
        let target = self
            .freeform
            .focused()
            .map(str::to_owned)
            .ok_or_else(|| BentoError::UnknownSlot(String::new()))?;
        let magnified = self.freeform.toggle_magnify(&target)?;
        if magnified {
            self.cancel_drag();
        }
        Ok(magnified)
    }

    /// Show `record` as a centered `70%` ephemeral overlay card without altering the split tree.
    pub fn set_ephemeral(&mut self, record: BentoSlotRecord) -> Result<(), BentoError> {
        let id = record.id.clone();
        self.freeform.set_ephemeral(id.clone())?;
        if !self.slots.contains_key(&id) {
            self.ephemeral_only = Some(id.clone());
        }
        self.slots.insert(id, record);
        self.cancel_drag();
        Ok(())
    }

    /// Dismiss the active ephemeral overlay card.
    pub fn clear_ephemeral(&mut self) -> Option<String> {
        let removed = self.freeform.clear_ephemeral()?;
        if self.ephemeral_only.as_deref() == Some(removed.as_str()) {
            self.slots.remove(&removed);
            self.ephemeral_only = None;
        }
        Some(removed)
    }

    /// Promote the active ephemeral overlay permanently into the Freeform tree.
    pub fn promote_ephemeral(&mut self, dir: Direction) -> Result<String, BentoError> {
        let promoted = self.freeform.promote_ephemeral(dir)?;
        if self.ephemeral_only.as_deref() == Some(promoted.as_str()) {
            self.ephemeral_only = None;
        }
        self.ensure_record(&promoted);
        Ok(promoted)
    }

    /// Keyboard divider resize for the focused pane.
    ///
    /// Matches `LayoutModel::adjust_focused_split` semantics in both modes:
    /// `Right`/`Down` grows the focused pane and `Left`/`Up` shrinks it.
    pub fn resize_focused_divider(&mut self, dir: FocusDirection, step: f32) -> bool {
        if !step.is_finite() || step <= 0.0 {
            return false;
        }
        match self.mode {
            PageViewMode::Freeform => {
                let (Some(root), Some(focused)) = (self.freeform.root(), self.freeform.focused())
                else {
                    return false;
                };
                if self.freeform.magnified().is_some() {
                    return false;
                }
                let axis = match dir {
                    FocusDirection::Left | FocusDirection::Right => Axis::Horizontal,
                    FocusDirection::Up | FocusDirection::Down => Axis::Vertical,
                };
                let Some((split_id, is_first, cur_ratio)) =
                    find_ancestor_split_for_axis(root, focused, axis)
                else {
                    return false;
                };
                let grow = matches!(dir, FocusDirection::Right | FocusDirection::Down);
                let delta = if grow == is_first { step } else { -step };
                let next = (cur_ratio + delta).clamp(MIN_RATIO, MAX_RATIO);
                if (next - cur_ratio).abs() < 1e-4 {
                    return false;
                }
                self.freeform.set_ratio(split_id, next).is_ok()
            }
            PageViewMode::Preset => {
                let area = self.last_hits.content_area();
                let (w, h) = if area.width > 0 && area.height > 0 {
                    (area.width, area.height)
                } else {
                    (140, 40)
                };
                let mut model =
                    build_preset_model(&self.preset, self.capabilities, self.focused_preset_pane);
                if !model.adjust_focused_split(dir, w, h) {
                    return false;
                }
                self.preset.ratios = model.ratios.bounded().to_preset_ratios();
                self.focused_preset_pane = model.focused_pane();
                true
            }
            PageViewMode::Dashboard => false,
        }
    }

    /// Move focus geometrically toward `dir` within `area`.
    pub fn focus_direction(&mut self, dir: FocusDirection, area: Rect) -> Option<String> {
        match self.mode {
            PageViewMode::Freeform => {
                if self.freeform.magnified().is_some() {
                    return self.freeform.focused().map(str::to_owned);
                }
                let bounds = to_bento_rect(area);
                let eph = self.freeform.ephemeral();
                let rects: Vec<(String, Rect)> = self
                    .freeform
                    .compute_rects(bounds, self.gap)
                    .into_iter()
                    .filter(|(id, _)| Some(id.as_str()) != eph)
                    .map(|(id, r)| (id, to_cell_rect(r, area)))
                    .collect();
                let next = pick_directional_target(self.freeform.focused(), &rects, dir)?;
                let _ = self.freeform.focus(&next);
                Some(next)
            }
            PageViewMode::Preset => {
                let mut model =
                    build_preset_model(&self.preset, self.capabilities, self.focused_preset_pane);
                let next = model.focus_direction(dir, area.width, area.height)?;
                self.focused_preset_pane = Some(next);
                Some(
                    self.last_mapping
                        .bound
                        .get(next.as_str())
                        .cloned()
                        .unwrap_or_else(|| next.as_str().to_owned()),
                )
            }
            PageViewMode::Dashboard => self.dashboard.selected_agent.clone(),
        }
    }

    /// Cancel an active divider drag without altering already-committed ratios.
    pub fn cancel_drag(&mut self) -> bool {
        self.active_drag.take().is_some()
    }

    /// Process a mouse event against the rendered hit-test map.
    ///
    /// Divider dragging strictly requires `MouseButton::Left` held (`Drag(Left)`
    /// after `Down(Left)` on a divider hitbox). Plain `Moved` events only update
    /// hover state and can never drag or resize a pane.
    pub fn handle_mouse(&mut self, ev: MouseEvent, area: Rect) -> BentoMouseOutcome {
        if area.width == 0 || area.height == 0 {
            return BentoMouseOutcome::None;
        }
        let alt_held = ev.modifiers.contains(KeyModifiers::ALT);
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((eph_id, eph_rect)) = self.last_hits.ephemeral_rect()
                    && rect_contains(eph_rect, ev.column, ev.row)
                {
                    return BentoMouseOutcome::FocusPane(eph_id.to_owned());
                }
                if self.mode == PageViewMode::Freeform
                    && let Some(hit) = self.last_hits.hit_test_divider(ev.column, ev.row)
                {
                    let pos = match hit.axis {
                        Axis::Horizontal => f32::from(ev.column),
                        Axis::Vertical => f32::from(ev.row),
                    };
                    let cur_ratio = self
                        .freeform
                        .root()
                        .and_then(|r| split_ratio_of(r, hit.node))
                        .unwrap_or(0.5);
                    let (first_dims, second_dims) =
                        split_child_dims(self.freeform.root(), hit.node, hit.span, self.gap);
                    self.active_drag = Some(DividerDragState {
                        node: hit.node,
                        axis: hit.axis,
                        start_pos: pos,
                        current_pos: pos,
                        current_ratio: cur_ratio,
                        snapped_line: None,
                        snap_disabled: alt_held,
                        button_held: true,
                        first_dims,
                        second_dims,
                        tooltip_anchor: clamp_point(ev.column, ev.row, area),
                    });
                    return BentoMouseOutcome::DragStart {
                        node: hit.node,
                        axis: hit.axis,
                    };
                }
                if let Some(chip_id) = self.last_hits.hit_test_overflow(ev.column, ev.row) {
                    return BentoMouseOutcome::FocusOverflow(chip_id.to_owned());
                }
                if let Some(pane_id) = self.last_hits.hit_test_pane(ev.column, ev.row) {
                    let owned = pane_id.to_owned();
                    match self.mode {
                        PageViewMode::Freeform => {
                            let _ = self.freeform.focus(&owned);
                        }
                        PageViewMode::Preset => {
                            if let Some(pid) = self.preset_pane_for_target(&owned) {
                                self.focused_preset_pane = Some(pid);
                            }
                        }
                        PageViewMode::Dashboard => {
                            self.dashboard.selected_agent = Some(owned.clone());
                        }
                    }
                    return BentoMouseOutcome::FocusPane(owned);
                }
                BentoMouseOutcome::None
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(mut drag) = self.active_drag else {
                    return BentoMouseOutcome::None;
                };
                if !drag.button_held {
                    self.active_drag = None;
                    return BentoMouseOutcome::None;
                }
                let bounds = to_bento_rect(area);
                let raw_pos = match drag.axis {
                    Axis::Horizontal => f32::from(ev.column),
                    Axis::Vertical => f32::from(ev.row),
                };
                let (target_pos, snapped_line) = if alt_held {
                    (raw_pos, None)
                } else {
                    let lines = self.freeform.snap_lines(drag.node, bounds, self.gap);
                    let snapped = snap(raw_pos, &lines, self.snap_threshold);
                    let line = if (snapped - raw_pos).abs() > 1e-4
                        || lines.iter().any(|l| (l - raw_pos).abs() <= 1e-4)
                    {
                        Some(snapped)
                    } else {
                        None
                    };
                    (snapped, line)
                };
                let Some(ratio) = self.freeform.ratio_at(
                    drag.node,
                    target_pos,
                    bounds,
                    self.gap,
                    self.min_pane_cells,
                ) else {
                    self.active_drag = Some(drag);
                    return BentoMouseOutcome::None;
                };
                let _ = self.freeform.set_ratio(drag.node, ratio);
                let span = self
                    .freeform
                    .dividers(bounds, self.gap)
                    .into_iter()
                    .find(|d| d.node == drag.node)
                    .map_or(bounds, |d| d.span);
                let (first_dims, second_dims) =
                    split_child_dims(self.freeform.root(), drag.node, span, self.gap);
                drag.current_pos = target_pos;
                drag.current_ratio = ratio;
                drag.snapped_line = snapped_line;
                drag.snap_disabled = alt_held;
                drag.first_dims = first_dims;
                drag.second_dims = second_dims;
                drag.tooltip_anchor = clamp_point(ev.column, ev.row, area);
                self.active_drag = Some(drag);
                BentoMouseOutcome::DragUpdate {
                    node: drag.node,
                    ratio,
                    snapped: snapped_line.is_some(),
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(drag) = self.active_drag.take() {
                    return BentoMouseOutcome::DragEnd {
                        node: drag.node,
                        ratio: drag.current_ratio,
                    };
                }
                BentoMouseOutcome::None
            }
            MouseEventKind::Moved => {
                if self.active_drag.is_some() {
                    // Pointer moved without Drag(Left): do not drag; clear stale grab.
                    self.active_drag = None;
                    return BentoMouseOutcome::Cancelled;
                }
                let hovered = if self.mode == PageViewMode::Freeform {
                    self.last_hits
                        .hit_test_divider(ev.column, ev.row)
                        .map(|h| h.node)
                } else {
                    None
                };
                if hovered != self.hovered_divider {
                    self.hovered_divider = hovered;
                    BentoMouseOutcome::HoverDivider(hovered)
                } else {
                    BentoMouseOutcome::None
                }
            }
            MouseEventKind::Down(_) | MouseEventKind::Drag(_) | MouseEventKind::Up(_) => {
                BentoMouseOutcome::None
            }
            _ => BentoMouseOutcome::None,
        }
    }

    /// Optional keyboard shortcut router for BentoBox layout controls.
    pub fn handle_key(&mut self, key: KeyEvent, area: Rect) -> BentoKeyOutcome {
        if key.code == KeyCode::Esc {
            if self.cancel_drag() {
                return BentoKeyOutcome::DragCancelled;
            }
            if let Some(id) = self.clear_ephemeral() {
                return BentoKeyOutcome::EphemeralDismissed(id);
            }
            return BentoKeyOutcome::Ignored;
        }
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Left if alt => {
                if self.resize_focused_divider(FocusDirection::Left, DEFAULT_RESIZE_STEP) {
                    BentoKeyOutcome::Resized
                } else {
                    BentoKeyOutcome::Ignored
                }
            }
            KeyCode::Right if alt => {
                if self.resize_focused_divider(FocusDirection::Right, DEFAULT_RESIZE_STEP) {
                    BentoKeyOutcome::Resized
                } else {
                    BentoKeyOutcome::Ignored
                }
            }
            KeyCode::Up if alt => {
                if self.resize_focused_divider(FocusDirection::Up, DEFAULT_RESIZE_STEP) {
                    BentoKeyOutcome::Resized
                } else {
                    BentoKeyOutcome::Ignored
                }
            }
            KeyCode::Down if alt => {
                if self.resize_focused_divider(FocusDirection::Down, DEFAULT_RESIZE_STEP) {
                    BentoKeyOutcome::Resized
                } else {
                    BentoKeyOutcome::Ignored
                }
            }
            KeyCode::Char('h') if alt => self
                .focus_direction(FocusDirection::Left, area)
                .map_or(BentoKeyOutcome::Ignored, BentoKeyOutcome::Focused),
            KeyCode::Char('l') if alt => self
                .focus_direction(FocusDirection::Right, area)
                .map_or(BentoKeyOutcome::Ignored, BentoKeyOutcome::Focused),
            KeyCode::Char('k') if alt => self
                .focus_direction(FocusDirection::Up, area)
                .map_or(BentoKeyOutcome::Ignored, BentoKeyOutcome::Focused),
            KeyCode::Char('j') if alt => self
                .focus_direction(FocusDirection::Down, area)
                .map_or(BentoKeyOutcome::Ignored, BentoKeyOutcome::Focused),
            KeyCode::Char('z') if alt => match self.toggle_magnify() {
                Ok(mag) => BentoKeyOutcome::Magnified(mag),
                Err(_) => BentoKeyOutcome::Ignored,
            },
            KeyCode::Char('b') if alt => match self.balance(None) {
                Ok(()) => BentoKeyOutcome::Balanced,
                Err(_) => BentoKeyOutcome::Ignored,
            },
            KeyCode::Char('g') if alt => {
                match self.optimize(area, DEFAULT_CELL_PX, GridOptions::default()) {
                    Ok(plan) => BentoKeyOutcome::Optimized {
                        rows: plan.rows,
                        cols: plan.cols,
                    },
                    Err(_) => BentoKeyOutcome::Ignored,
                }
            }
            KeyCode::Char('m') if alt => {
                let next = match self.mode {
                    PageViewMode::Freeform => PageViewMode::Preset,
                    PageViewMode::Preset => PageViewMode::Dashboard,
                    PageViewMode::Dashboard => PageViewMode::Freeform,
                };
                self.switch_mode(next);
                BentoKeyOutcome::ModeSwitched(next)
            }
            _ => BentoKeyOutcome::Ignored,
        }
    }

    /// Generate a fresh unique slot ID (`slot-01`, `slot-02`, ...).
    pub fn alloc_slot_id(&mut self, prefix: &str) -> String {
        loop {
            let candidate = format!("{prefix}-{:02}", self.next_slot_seq);
            self.next_slot_seq = self.next_slot_seq.saturating_add(1);
            if !self.slots.contains_key(&candidate) && !self.freeform.contains(&candidate) {
                return candidate;
            }
        }
    }

    fn ensure_record(&mut self, id: &str) {
        if !self.slots.contains_key(id) {
            let accent = self.slots.len();
            self.slots.insert(
                id.to_owned(),
                BentoSlotRecord::new(id, id).with_accent(accent),
            );
        }
    }

    fn preset_pane_for_target(&self, target: &str) -> Option<PaneId> {
        let preset = LayoutPreset::for_tab(TabId::from_preset_kind(self.preset.kind));
        for spec in preset.panes {
            if spec.id.as_str() == target {
                return Some(spec.id);
            }
            if self
                .last_mapping
                .bound
                .get(spec.id.as_str())
                .map(String::as_str)
                == Some(target)
            {
                return Some(spec.id);
            }
        }
        None
    }
}

/// Ratatui [`StatefulWidget`] wrapper around [`render_bento`].
pub struct BentoView<'a> {
    theme: &'a TuiTheme,
}

impl<'a> BentoView<'a> {
    pub const fn new(theme: &'a TuiTheme) -> Self {
        Self { theme }
    }
}

impl StatefulWidget for BentoView<'_> {
    type State = BentoController;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        render_bento(state, self.theme, area, buf);
    }
}

/// Render the active BentoBox mode using each slot's stored [`BentoSlotRecord::lines`].
pub fn render_bento(ctrl: &mut BentoController, theme: &TuiTheme, area: Rect, buf: &mut Buffer) {
    let unicode = ctrl.unicode;
    render_bento_with(ctrl, theme, area, buf, |rec, inner, th, focused, b| {
        render_default_slot_body(rec, inner, th, focused, unicode, b);
    });
}

/// Render the active BentoBox mode with a caller-supplied slot body callback.
pub fn render_bento_with<F>(
    ctrl: &mut BentoController,
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    mut render_slot: F,
) where
    F: FnMut(&BentoSlotRecord, Rect, &TuiTheme, bool, &mut Buffer),
{
    ctrl.last_hits.clear();
    if area.width == 0 || area.height == 0 {
        ctrl.last_breakpoint = Breakpoint::Zero;
        return;
    }
    ctrl.last_breakpoint = Breakpoint::for_size(area.width, area.height);
    ctrl.last_hits.content_area = area;
    fill_rect(buf, area, theme.canvas_style());

    match ctrl.mode {
        PageViewMode::Freeform => render_freeform(ctrl, theme, area, buf, &mut render_slot),
        PageViewMode::Preset => render_preset(ctrl, theme, area, buf, &mut render_slot),
        PageViewMode::Dashboard => render_dashboard_stub(ctrl, theme, area, buf),
    }

    if let Some(eph_id) = ctrl.freeform.ephemeral().map(str::to_owned) {
        render_ephemeral_overlay(ctrl, &eph_id, theme, area, buf, &mut render_slot);
    }

    if ctrl.mode == PageViewMode::Freeform
        && let Some(drag) = ctrl.active_drag
    {
        render_drag_overlays(drag, theme, area, ctrl.unicode, buf);
    }
}

fn render_freeform<F>(
    ctrl: &mut BentoController,
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    render_slot: &mut F,
) where
    F: FnMut(&BentoSlotRecord, Rect, &TuiTheme, bool, &mut Buffer),
{
    let bounds = to_bento_rect(area);
    let eph = ctrl.freeform.ephemeral().map(str::to_owned);
    let focused_id = ctrl.freeform.focused().map(str::to_owned);
    let magnified_id = ctrl.freeform.magnified().map(str::to_owned);

    let pane_rects: Vec<(String, BentoRect)> = ctrl
        .freeform
        .compute_rects(bounds, ctrl.gap)
        .into_iter()
        .filter(|(id, _)| eph.as_deref() != Some(id.as_str()))
        .collect();

    if pane_rects.is_empty() {
        let label = "No panes open — split or place a slot";
        write_centered_dim(buf, area, label, theme, ctrl.unicode);
        return;
    }

    // Draw draggable dividers underneath pane borders when not magnified.
    let dividers = ctrl.freeform.dividers(bounds, ctrl.gap);
    for div in dividers {
        let gutter = divider_cell_rect(&div, area);
        ctrl.last_hits.dividers.push(DividerHit {
            node: div.node,
            axis: div.axis,
            gutter,
            logical_gutter: div.gutter,
            span: div.span,
        });
        let is_dragged = ctrl.active_drag.is_some_and(|d| d.node == div.node);
        let is_hovered = ctrl.hovered_divider == Some(div.node);
        draw_divider(
            buf,
            gutter,
            div.axis,
            is_dragged,
            is_hovered,
            ctrl.unicode,
            theme,
        );
    }

    for (id, logical) in pane_rects {
        let rect = to_cell_rect(logical, area);
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let focused = focused_id.as_deref() == Some(id.as_str()) && eph.is_none();
        let is_magnified = magnified_id.as_deref() == Some(id.as_str());
        let fallback = BentoSlotRecord::new(&id, &id);
        let record = ctrl.slots.get(&id).unwrap_or(&fallback);
        let suffix = if is_magnified { Some("[ZOOM]") } else { None };
        let inner = draw_pane_frame(buf, rect, record, focused, suffix, ctrl.unicode, theme);
        if inner.width > 0 && inner.height > 0 {
            render_slot(record, inner, theme, focused, buf);
        }
        ctrl.last_hits.pane_rects.push((id, rect));
    }
}

fn render_preset<F>(
    ctrl: &mut BentoController,
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    render_slot: &mut F,
) where
    F: FnMut(&BentoSlotRecord, Rect, &TuiTheme, bool, &mut Buffer),
{
    let mapping = ctrl.recompute_preset_mapping();
    let (_, probe_panes) = compute_preset_rects(
        &ctrl.preset,
        area,
        ctrl.capabilities,
        ctrl.focused_preset_pane,
    );
    let visible_slots: BTreeSet<String> = probe_panes
        .iter()
        .filter(|(_, _, vis)| *vis == Visibility::Visible)
        .map(|(name, _, _)| name.clone())
        .collect();

    let mut dock_slots = mapping.overflow.clone();
    let mut seen_dock: BTreeSet<String> = dock_slots.iter().cloned().collect();
    for (slot_name, block_id) in &mapping.bound {
        if !visible_slots.contains(slot_name) && seen_dock.insert(block_id.clone()) {
            dock_slots.push(block_id.clone());
        }
    }
    ctrl.overflow_dock = dock_slots.clone();

    let show_dock = !dock_slots.is_empty() && area.height >= 2;
    let main_area = if show_dock {
        Rect::new(area.x, area.y, area.width, area.height - 1)
    } else {
        area
    };

    let (bp, panes) = compute_preset_rects(
        &ctrl.preset,
        main_area,
        ctrl.capabilities,
        ctrl.focused_preset_pane,
    );
    ctrl.last_breakpoint = bp;

    let focused_name = ctrl.focused_preset_pane.map(PaneId::as_str);
    let eph_active = ctrl.freeform.ephemeral().is_some();

    for (slot_name, rect, vis) in panes {
        if vis != Visibility::Visible || rect.width == 0 || rect.height == 0 {
            continue;
        }
        let focused = focused_name == Some(slot_name.as_str()) && !eph_active;
        if let Some(block_id) = mapping.bound.get(&slot_name) {
            let fallback = BentoSlotRecord::new(block_id, block_id);
            let record = ctrl.slots.get(block_id).unwrap_or(&fallback);
            let slot_tag = format!("[{slot_name}]");
            let inner = draw_pane_frame(
                buf,
                rect,
                record,
                focused,
                Some(slot_tag.as_str()),
                ctrl.unicode,
                theme,
            );
            if inner.width > 0 && inner.height > 0 {
                render_slot(record, inner, theme, focused, buf);
            }
            ctrl.last_hits.pane_rects.push((block_id.clone(), rect));
        } else {
            let empty_record = BentoSlotRecord::new(&slot_name, &slot_name)
                .with_status(StatusTone::Idle)
                .with_lines(["unbound preset slot"]);
            let inner = draw_pane_frame(
                buf,
                rect,
                &empty_record,
                focused,
                Some("[empty]"),
                ctrl.unicode,
                theme,
            );
            if inner.width > 0 && inner.height > 0 {
                write_centered_dim(buf, inner, "unbound", theme, ctrl.unicode);
            }
            ctrl.last_hits.pane_rects.push((slot_name, rect));
        }
    }

    if show_dock {
        let dock_area = Rect::new(area.x, area.y + main_area.height, area.width, 1);
        render_overflow_dock(ctrl, &dock_slots, dock_area, theme, buf);
    }
}

fn render_overflow_dock(
    ctrl: &mut BentoController,
    dock_slots: &[String],
    area: Rect,
    theme: &TuiTheme,
    buf: &mut Buffer,
) {
    let base = theme.l2_style();
    fill_rect(buf, area, base);
    let right = area.x.saturating_add(area.width);
    let mut x = area.x;
    let prefix = format!(" Overflow ({}) ", dock_slots.len());
    x = write_span(
        buf,
        x,
        area.y,
        right,
        &prefix,
        theme.badge_style(BadgeKind::Mode),
    );
    x = x.saturating_add(1);

    let dot = if ctrl.unicode { "●" } else { "*" };
    for (idx, slot_id) in dock_slots.iter().enumerate() {
        let rem = usize::from(right.saturating_sub(x));
        if rem < 6 {
            let left = dock_slots.len().saturating_sub(idx);
            let more = format!("(+{left} more)");
            if rem >= more.len() {
                write_span(buf, x, area.y, right, &more, theme.dim_style());
            }
            break;
        }
        let title = ctrl
            .slots
            .get(slot_id)
            .map_or(slot_id.as_str(), |r| r.title.as_str());
        let tone = ctrl
            .slots
            .get(slot_id)
            .map_or(StatusTone::Idle, |r| r.status);
        let max_label = rem.saturating_sub(5).clamp(2, 16);
        let label = truncate_end_width(title, max_label, ctrl.unicode);
        let chip_start = x;
        let chip_style = theme.chip_style();
        x = write_span(buf, x, area.y, right, " ", chip_style);
        x = write_span(
            buf,
            x,
            area.y,
            right,
            dot,
            chip_style.patch(theme.status_style(tone)),
        );
        x = write_span(buf, x, area.y, right, " ", chip_style);
        x = write_span(buf, x, area.y, right, &label, chip_style);
        x = write_span(buf, x, area.y, right, " ", chip_style);
        let width = x.saturating_sub(chip_start);
        if width > 0 {
            ctrl.last_hits
                .overflow_chips
                .push((slot_id.clone(), Rect::new(chip_start, area.y, width, 1)));
        }
        x = x.saturating_add(1);
    }
}

fn render_dashboard_stub(ctrl: &BentoController, theme: &TuiTheme, area: Rect, buf: &mut Buffer) {
    let live = ctrl.live_slot_ids();
    let header = format!(
        "Dashboard (live slots: {}, filter: {:?}, suspend_vt: {})",
        live.len(),
        ctrl.dashboard.filter,
        ctrl.dashboard.headless_suspend_vt
    );
    let mut lines = vec![header];
    for id in live.iter().take(usize::from(area.height.saturating_sub(3))) {
        let title = ctrl.slots.get(id).map_or(id.as_str(), |r| r.title.as_str());
        lines.push(format!("  - {title} ({id})"));
    }
    let rec = BentoSlotRecord::new("dashboard", "Agent Dashboard")
        .with_status(StatusTone::Info)
        .with_lines(lines);
    let inner = draw_pane_frame(buf, area, &rec, true, Some("[DAG]"), ctrl.unicode, theme);
    if inner.width > 0 && inner.height > 0 {
        render_default_slot_body(&rec, inner, theme, true, ctrl.unicode, buf);
    }
}

fn render_ephemeral_overlay<F>(
    ctrl: &mut BentoController,
    eph_id: &str,
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    render_slot: &mut F,
) where
    F: FnMut(&BentoSlotRecord, Rect, &TuiTheme, bool, &mut Buffer),
{
    apply_scrim(buf, area, theme);
    let logical = to_bento_rect(area).centered(EPHEMERAL_SCALE);
    let mut card = to_cell_rect(logical, area);
    if card.width < 12 && area.width >= 12 {
        let w = 12.min(area.width);
        card.x = area.x + (area.width - w) / 2;
        card.width = w;
    }
    if card.height < 5 && area.height >= 5 {
        let h = 5.min(area.height);
        card.y = area.y + (area.height - h) / 2;
        card.height = h;
    }
    if card.width == 0 || card.height == 0 {
        return;
    }
    fill_rect(buf, card, theme.elevated_style());
    let fallback = BentoSlotRecord::new(eph_id, eph_id);
    let record = ctrl.slots.get(eph_id).unwrap_or(&fallback);
    let inner = draw_pane_frame(
        buf,
        card,
        record,
        true,
        Some("[OVERLAY]"),
        ctrl.unicode,
        theme,
    );
    if inner.width > 0 && inner.height > 0 {
        render_slot(record, inner, theme, true, buf);
    }
    ctrl.last_hits.ephemeral_rect = Some((eph_id.to_owned(), card));
}

fn render_drag_overlays(
    drag: DividerDragState,
    theme: &TuiTheme,
    area: Rect,
    unicode: bool,
    buf: &mut Buffer,
) {
    if !drag.snap_disabled
        && let Some(line_pos) = drag.snapped_line
    {
        let snap_style = Style::default()
            .fg(theme.resolve_color(theme.tokens().accent))
            .add_modifier(Modifier::DIM);
        match drag.axis {
            Axis::Horizontal => {
                let col = line_pos
                    .round()
                    .clamp(f32::from(area.x), f32::from(area.right().saturating_sub(1)))
                    as u16;
                let glyph = if unicode { "┊" } else { ":" };
                for y in area.y..area.bottom() {
                    if let Some(cell) = buf.cell_mut((col, y)) {
                        cell.set_symbol(glyph);
                        cell.set_style(snap_style);
                    }
                }
            }
            Axis::Vertical => {
                let row = line_pos.round().clamp(
                    f32::from(area.y),
                    f32::from(area.bottom().saturating_sub(1)),
                ) as u16;
                let glyph = if unicode { "┈" } else { "." };
                for x in area.x..area.right() {
                    if let Some(cell) = buf.cell_mut((x, row)) {
                        cell.set_symbol(glyph);
                        cell.set_style(snap_style);
                    }
                }
            }
        }
    }

    let text = format!(" {} ", drag.tooltip_text());
    let inner_w = UnicodeWidthStr::width(text.as_str()) as u16;
    let tip_w = inner_w.saturating_add(2).min(area.width);
    let tip_h = 3u16.min(area.height);
    if tip_w < 4 || tip_h == 0 {
        return;
    }
    let anchor_x = drag.tooltip_anchor.0.saturating_add(1);
    let anchor_y = drag.tooltip_anchor.1.saturating_sub(1);
    let tip_x = anchor_x.max(area.x).min(area.right().saturating_sub(tip_w));
    let tip_y = anchor_y
        .max(area.y)
        .min(area.bottom().saturating_sub(tip_h));
    let tip_rect = Rect::new(tip_x, tip_y, tip_w, tip_h);
    let style = theme.elevated_style().add_modifier(Modifier::BOLD);
    let border_style = Style::default()
        .fg(theme.resolve_color(theme.tokens().focus_ring))
        .add_modifier(Modifier::BOLD);
    let border_style = if theme.depth() == ColorDepth::Mono {
        border_style
    } else {
        border_style.bg(theme.resolve_color(theme.tokens().bg_elevated))
    };

    fill_rect(buf, tip_rect, style);
    if tip_h >= 3 {
        let bset = TuiTheme::pane_border_set(false, unicode);
        draw_border_box(buf, tip_rect, bset, border_style);
        let max_text = usize::from(tip_w.saturating_sub(2));
        let clipped = truncate_end_width(&text, max_text, unicode);
        write_span(
            buf,
            tip_rect.x + 1,
            tip_rect.y + 1,
            tip_rect.right() - 1,
            &clipped,
            style,
        );
    } else {
        let max_text = usize::from(tip_w);
        let clipped = truncate_end_width(&text, max_text, unicode);
        write_span(
            buf,
            tip_rect.x,
            tip_rect.y,
            tip_rect.right(),
            &clipped,
            style,
        );
    }
}

fn draw_pane_frame(
    buf: &mut Buffer,
    rect: Rect,
    record: &BentoSlotRecord,
    focused: bool,
    tag: Option<&str>,
    unicode: bool,
    theme: &TuiTheme,
) -> Rect {
    let surface = theme.surface_style();
    fill_rect(buf, rect, surface);

    if rect.width < 2 || rect.height < 2 {
        let title_style = theme.pane_title_style(focused);
        let clipped = truncate_end_width(&record.title, usize::from(rect.width), unicode);
        write_span(buf, rect.x, rect.y, rect.right(), &clipped, title_style);
        return Rect::default();
    }

    let bset = TuiTheme::pane_border_set(focused, unicode);
    let mut border_style = theme.border_style(focused);
    if focused
        && theme.depth() != ColorDepth::Mono
        && let Some(idx) = record.accent_index
    {
        border_style = border_style.fg(theme.accent_color(idx));
    }
    draw_border_box(buf, rect, bset, border_style);

    // Header title strip embedded on the top border row.
    let inner_right = rect.right().saturating_sub(1);
    let mut x = rect.x.saturating_add(1);
    if inner_right > x.saturating_add(1) {
        let title_style = theme.pane_title_style(focused);
        let dot = if unicode { "●" } else { "*" };
        let status_style = title_style.patch(theme.status_style(record.status));
        x = write_span(buf, x, rect.y, inner_right, " ", title_style);
        x = write_span(buf, x, rect.y, inner_right, dot, status_style);
        x = write_span(buf, x, rect.y, inner_right, " ", title_style);

        let tag_w = tag.map_or(0, |t| UnicodeWidthStr::width(t) + 1);
        let badge_w = record
            .badge
            .as_deref()
            .map_or(0, |b| UnicodeWidthStr::width(b) + 1);
        let total_rem = usize::from(inner_right.saturating_sub(x));
        let title_budget = total_rem
            .saturating_sub(tag_w + badge_w + 1)
            .max(total_rem.min(3));
        let title = truncate_end_width(&record.title, title_budget, unicode);
        x = write_span(buf, x, rect.y, inner_right, &title, title_style);

        if let Some(badge) = record.badge.as_deref()
            && usize::from(inner_right.saturating_sub(x)) > UnicodeWidthStr::width(badge) + 1
        {
            x = write_span(buf, x, rect.y, inner_right, " ", title_style);
            x = write_span(
                buf,
                x,
                rect.y,
                inner_right,
                badge,
                theme.badge_style(BadgeKind::Info),
            );
        }

        if let Some(tag_text) = tag {
            let tw = UnicodeWidthStr::width(tag_text) as u16;
            if inner_right > x.saturating_add(tw + 1) {
                let tag_x = inner_right.saturating_sub(tw + 1);
                let tag_style = if focused {
                    theme.badge_style(BadgeKind::Mode)
                } else {
                    title_style.patch(theme.dim_style())
                };
                write_span(buf, tag_x, rect.y, inner_right, tag_text, tag_style);
            }
        }
        if x < inner_right {
            write_span(buf, x, rect.y, x.saturating_add(1), " ", title_style);
        }
    }

    Rect::new(
        rect.x.saturating_add(1),
        rect.y.saturating_add(1),
        rect.width.saturating_sub(2),
        rect.height.saturating_sub(2),
    )
}

fn render_default_slot_body(
    record: &BentoSlotRecord,
    inner: Rect,
    theme: &TuiTheme,
    focused: bool,
    unicode: bool,
    buf: &mut Buffer,
) {
    let body_style = if focused {
        theme.surface_style()
    } else {
        theme
            .surface_style()
            .fg(theme.resolve_color(theme.tokens().text_secondary))
    };
    let right = inner.right();
    for (row_idx, line) in record.lines.iter().enumerate() {
        let y = inner.y.saturating_add(row_idx as u16);
        if y >= inner.bottom() {
            break;
        }
        let clipped = truncate_end_width(line, usize::from(inner.width), unicode);
        write_span(buf, inner.x, y, right, &clipped, body_style);
    }
}

fn draw_divider(
    buf: &mut Buffer,
    gutter: Rect,
    axis: Axis,
    dragged: bool,
    hovered: bool,
    unicode: bool,
    theme: &TuiTheme,
) {
    let color = if dragged {
        theme.tokens().focus_ring
    } else if hovered {
        theme.tokens().accent
    } else {
        theme.tokens().hairline_strong
    };
    let mut style = Style::default().fg(theme.resolve_color(color));
    if theme.depth() != ColorDepth::Mono {
        style = style.bg(theme.resolve_color(theme.tokens().bg_canvas));
    }
    if dragged || hovered {
        style = style.add_modifier(Modifier::BOLD);
    }
    let glyph = match (axis, dragged, unicode) {
        (Axis::Horizontal, true, true) => "┃",
        (Axis::Horizontal, false, true) => "│",
        (Axis::Vertical, true, true) => "━",
        (Axis::Vertical, false, true) => "─",
        (Axis::Horizontal, _, false) => "|",
        (Axis::Vertical, _, false) => "-",
    };
    for y in gutter.y..gutter.bottom() {
        for x in gutter.x..gutter.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(glyph);
                cell.set_style(style);
            }
        }
    }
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

fn apply_scrim(buf: &mut Buffer, area: Rect, theme: &TuiTheme) {
    let mono = theme.depth() == ColorDepth::Mono;
    let scrim_bg = theme.resolve_color(theme.tokens().bg_window);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                let mut s = cell.style().add_modifier(Modifier::DIM);
                if !mono {
                    s = s.bg(scrim_bg);
                }
                cell.set_style(s);
            }
        }
    }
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

fn to_bento_rect(rect: Rect) -> BentoRect {
    BentoRect::new(
        f32::from(rect.x),
        f32::from(rect.y),
        f32::from(rect.width),
        f32::from(rect.height),
    )
}

fn to_cell_rect(r: BentoRect, bounds: Rect) -> Rect {
    let min_x = f32::from(bounds.x);
    let max_x = f32::from(bounds.right());
    let min_y = f32::from(bounds.y);
    let max_y = f32::from(bounds.bottom());
    let x0 = r.x.round().clamp(min_x, max_x) as u16;
    let y0 = r.y.round().clamp(min_y, max_y) as u16;
    let x1 = (r.x + r.w).round().clamp(min_x, max_x) as u16;
    let y1 = (r.y + r.h).round().clamp(min_y, max_y) as u16;
    Rect::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
}

fn divider_cell_rect(div: &crate::synergy::bento::Divider, bounds: Rect) -> Rect {
    let mut r = to_cell_rect(div.gutter, bounds);
    match div.axis {
        Axis::Horizontal => {
            if r.width == 0 {
                let col = div.gutter.x.round().clamp(
                    f32::from(bounds.x),
                    f32::from(bounds.right().saturating_sub(1)),
                ) as u16;
                r.x = col;
                r.width = 1.min(bounds.width);
            }
        }
        Axis::Vertical => {
            if r.height == 0 {
                let row = div.gutter.y.round().clamp(
                    f32::from(bounds.y),
                    f32::from(bounds.bottom().saturating_sub(1)),
                ) as u16;
                r.y = row;
                r.height = 1.min(bounds.height);
            }
        }
    }
    r
}

const fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn clamp_point(col: u16, row: u16, area: Rect) -> (u16, u16) {
    (
        col.clamp(area.x, area.right().saturating_sub(1)),
        row.clamp(area.y, area.bottom().saturating_sub(1)),
    )
}

fn split_ratio_of(root: &FreeformNode, target_id: NodeId) -> Option<f32> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let FreeformNode::Split {
            id,
            ratio,
            first,
            second,
            ..
        } = node
        {
            if *id == target_id {
                return Some(*ratio);
            }
            stack.push(second);
            stack.push(first);
        }
    }
    None
}

fn subtree_cells(node: &FreeformNode, axis: Axis) -> usize {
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

fn split_child_dims(
    root: Option<&FreeformNode>,
    target_id: NodeId,
    span: BentoRect,
    gap: f32,
) -> ((u16, u16), (u16, u16)) {
    let Some(root) = root else {
        return ((0, 0), (0, 0));
    };
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let FreeformNode::Split {
            id,
            axis,
            ratio,
            first,
            second,
        } = node
        {
            if *id == target_id {
                let gap = gap.max(0.0);
                let ca = subtree_cells(first, *axis);
                let cb = subtree_cells(second, *axis);
                let extent = match axis {
                    Axis::Horizontal => span.w,
                    Axis::Vertical => span.h,
                };
                let avail = extent - gap.min(extent);
                let inner = (ca + cb).saturating_sub(2) as f32 * gap;
                let adj_ratio = if avail <= inner || avail <= 0.0 {
                    *ratio
                } else {
                    let content = avail - inner;
                    let first_ext = content * *ratio + ca.saturating_sub(1) as f32 * gap;
                    (first_ext / avail).clamp(0.0, 1.0)
                };
                let (a, b) = span.split(*axis, adj_ratio, gap);
                return (
                    (a.w.round().max(0.0) as u16, a.h.round().max(0.0) as u16),
                    (b.w.round().max(0.0) as u16, b.h.round().max(0.0) as u16),
                );
            }
            stack.push(second);
            stack.push(first);
        }
    }
    ((0, 0), (0, 0))
}

fn find_ancestor_split_for_axis(
    root: &FreeformNode,
    slot_id: &str,
    want_axis: Axis,
) -> Option<(NodeId, bool, f32)> {
    let mut path: Vec<(NodeId, Axis, bool, f32)> = Vec::new();
    fn walk(node: &FreeformNode, slot_id: &str, path: &mut Vec<(NodeId, Axis, bool, f32)>) -> bool {
        match node {
            FreeformNode::Leaf { slot_id: s } => s == slot_id,
            FreeformNode::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                path.push((*id, *axis, true, *ratio));
                if walk(first, slot_id, path) {
                    return true;
                }
                path.pop();
                path.push((*id, *axis, false, *ratio));
                if walk(second, slot_id, path) {
                    return true;
                }
                path.pop();
                false
            }
        }
    }
    if !walk(root, slot_id, &mut path) {
        return None;
    }
    path.into_iter()
        .rev()
        .find(|(_, axis, _, _)| *axis == want_axis)
        .map(|(id, _, is_first, ratio)| (id, is_first, ratio))
}

fn pick_directional_target(
    current_id: Option<&str>,
    rects: &[(String, Rect)],
    dir: FocusDirection,
) -> Option<String> {
    if rects.is_empty() {
        return None;
    }
    let Some(cur_id) = current_id else {
        return rects.first().map(|(id, _)| id.clone());
    };
    let Some((_, cur_rect)) = rects.iter().find(|(id, _)| id == cur_id) else {
        return rects.first().map(|(id, _)| id.clone());
    };
    let cx = i32::from(cur_rect.x) + i32::from(cur_rect.width) / 2;
    let cy = i32::from(cur_rect.y) + i32::from(cur_rect.height) / 2;
    let mut best: Option<((u8, u32, u32), &str)> = None;
    for (id, rect) in rects {
        if id == cur_id || rect.width == 0 || rect.height == 0 {
            continue;
        }
        let tx = i32::from(rect.x) + i32::from(rect.width) / 2;
        let ty = i32::from(rect.y) + i32::from(rect.height) / 2;
        let (primary, secondary) = match dir {
            FocusDirection::Left if tx < cx => (cx - tx, (ty - cy).unsigned_abs()),
            FocusDirection::Right if tx > cx => (tx - cx, (ty - cy).unsigned_abs()),
            FocusDirection::Up if ty < cy => (cy - ty, (tx - cx).unsigned_abs()),
            FocusDirection::Down if ty > cy => (ty - cy, (tx - cx).unsigned_abs()),
            _ => continue,
        };
        let overlap = if dir.is_horizontal() {
            cur_rect.y < rect.bottom() && rect.y < cur_rect.bottom()
        } else {
            cur_rect.x < rect.right() && rect.x < cur_rect.right()
        };
        let score = (
            u8::from(!overlap),
            u32::try_from(primary).unwrap_or(u32::MAX),
            secondary,
        );
        if best.is_none_or(|(b, _)| score < b) {
            best = Some((score, id.as_str()));
        }
    }
    if let Some((_, id)) = best {
        return Some(id.to_owned());
    }
    let idx = rects.iter().position(|(id, _)| id == cur_id).unwrap_or(0);
    let next = if dir.is_forward() {
        (idx + 1) % rects.len()
    } else {
        (idx + rects.len() - 1) % rects.len()
    };
    Some(rects[next].0.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synergy::tokens::ThemeMode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn render_to_terminal(
        ctrl: &mut BentoController,
        theme: &TuiTheme,
        width: u16,
        height: u16,
    ) -> Terminal<TestBackend> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test backend");
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_bento(ctrl, theme, area, frame.buffer_mut());
            })
            .expect("draw");
        terminal
    }

    fn buffer_text(buf: &Buffer) -> String {
        let mut out = String::new();
        let area = buf.area;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if let Some(cell) = buf.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }

    fn seeded_freeform(n: usize) -> BentoController {
        let mut ctrl = BentoController::new(PageViewMode::Freeform, PresetKind::Project);
        for i in 1..=n {
            let id = format!("blk-{i:02}");
            ctrl.register_slot(
                BentoSlotRecord::new(&id, format!("Pane {i}"))
                    .with_status(if i == 1 {
                        StatusTone::Running
                    } else {
                        StatusTone::Ok
                    })
                    .with_accent(i - 1)
                    .with_generation(100 + i as u64)
                    .with_lines([format!("body line {i}")]),
            );
        }
        let first = "blk-01".to_owned();
        ctrl.split_h(first).expect("root");
        for i in 2..=n {
            let id = format!("blk-{i:02}");
            ctrl.place(id).expect("place");
        }
        ctrl
    }

    #[test]
    fn freeform_splits_place_balance_add_root_grid_and_optimize() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let mut ctrl = BentoController::new(PageViewMode::Freeform, PresetKind::Project);
        ctrl.split_h("a").expect("root a");
        ctrl.split_h("b").expect("split b");
        ctrl.split_v("c").expect("split c");
        assert_eq!(ctrl.freeform().slots().len(), 3);

        ctrl.place("d").expect("place d");
        ctrl.add_root("footer", Direction::Down).expect("add root");
        ctrl.balance(None).expect("balance");
        assert_eq!(ctrl.freeform().slots().len(), 5);

        let term = render_to_terminal(&mut ctrl, &theme, 140, 40);
        let txt = buffer_text(term.backend().buffer());
        assert!(txt.contains("a"));
        assert!(txt.contains("footer"));
        assert_eq!(ctrl.last_hits().pane_rects().len(), 5);
        assert_eq!(ctrl.last_hits().dividers().len(), 4);

        // Tile explicit 2x3 grid with 6 slots.
        let six: Vec<String> = (1..=6).map(|i| format!("g-{i}")).collect();
        ctrl.tile_grid_slots(&six, 2, 3).expect("tile 2x3");
        let term_grid = render_to_terminal(&mut ctrl, &theme, 140, 40);
        assert_eq!(ctrl.last_hits().pane_rects().len(), 6);
        assert!(buffer_text(term_grid.backend().buffer()).contains("g-6"));

        // Optimize grid adapts to 220x60 ultrawide viewport.
        let plan = ctrl
            .optimize(
                Rect::new(0, 0, 220, 60),
                DEFAULT_CELL_PX,
                GridOptions::default(),
            )
            .expect("optimize");
        assert!(usize::from(plan.rows) * usize::from(plan.cols) >= ctrl.live_slot_ids().len());

        // Keyboard close refuses the last remaining slot.
        let mut single = BentoController::new(PageViewMode::Freeform, PresetKind::Project);
        single.split_h("only").expect("single");
        assert!(matches!(
            single.close_focused(),
            Err(BentoError::LastSlot(_))
        ));
    }

    #[test]
    fn freeform_focus_borders_inactive_dim_magnify_and_ephemeral_overlay() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let mut ctrl = seeded_freeform(2);
        ctrl.freeform.focus("blk-01").expect("focus blk-01");

        let term = render_to_terminal(&mut ctrl, &theme, 140, 40);
        let buf = term.backend().buffer();
        let focused_rect = ctrl
            .last_hits()
            .pane_rects()
            .iter()
            .find(|(id, _)| id == "blk-01")
            .unwrap()
            .1;
        let inactive_rect = ctrl
            .last_hits()
            .pane_rects()
            .iter()
            .find(|(id, _)| id == "blk-02")
            .unwrap()
            .1;
        assert_eq!(
            buf.cell((focused_rect.x, focused_rect.y)).unwrap().symbol(),
            "┏"
        );
        assert_eq!(
            buf.cell((inactive_rect.x, inactive_rect.y))
                .unwrap()
                .symbol(),
            "╭"
        );
        // Active title uses bold; inactive title is dimmed without bold.
        let active_title_mod = buf
            .cell((focused_rect.x + 4, focused_rect.y))
            .unwrap()
            .modifier;
        let inactive_title_mod = buf
            .cell((inactive_rect.x + 4, inactive_rect.y))
            .unwrap()
            .modifier;
        assert!(active_title_mod.contains(Modifier::BOLD));
        assert!(!inactive_title_mod.contains(Modifier::BOLD));

        // Magnify hides dividers and shows [ZOOM].
        assert!(ctrl.toggle_magnify().expect("magnify"));
        let term_mag = render_to_terminal(&mut ctrl, &theme, 140, 40);
        assert!(ctrl.last_hits().dividers().is_empty());
        assert_eq!(ctrl.last_hits().pane_rects().len(), 1);
        assert!(buffer_text(term_mag.backend().buffer()).contains("[ZOOM]"));
        assert!(!ctrl.toggle_magnify().expect("unmagnify"));

        // Ephemeral centered 70% overlay with scrim.
        ctrl.set_ephemeral(BentoSlotRecord::new("peek", "Quick Peek").with_lines(["overlay body"]))
            .expect("ephemeral");
        let term_eph = render_to_terminal(&mut ctrl, &theme, 140, 40);
        let (_, eph_rect) = ctrl.last_hits().ephemeral_rect().expect("eph rect");
        assert!((f32::from(eph_rect.width) - 140.0 * EPHEMERAL_SCALE).abs() <= 1.0);
        assert!((f32::from(eph_rect.height) - 40.0 * EPHEMERAL_SCALE).abs() <= 1.0);
        // Underlying corner cell receives DIM scrim.
        let corner = term_eph.backend().buffer().cell((0, 0)).unwrap();
        assert!(corner.modifier.contains(Modifier::DIM));
        assert!(buffer_text(term_eph.backend().buffer()).contains("[OVERLAY]"));

        // Dismiss cleans ephemeral-only record cleanly.
        assert_eq!(ctrl.clear_ephemeral().as_deref(), Some("peek"));
        assert!(ctrl.slot("peek").is_none());
    }

    #[test]
    fn divider_drag_requires_left_button_snaps_unless_alt_and_shows_tooltip() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let mut ctrl = seeded_freeform(2);
        let area = Rect::new(0, 0, 140, 40);
        render_to_terminal(&mut ctrl, &theme, area.width, area.height);
        let div = ctrl.last_hits().dividers()[0];
        let grab_col = div.gutter.x;
        let grab_row = div.gutter.y + 5;

        // Moving without Left pressed must never drag.
        let moved = ctrl.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Moved,
                column: grab_col + 10,
                row: grab_row,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert!(matches!(
            moved,
            BentoMouseOutcome::HoverDivider(_) | BentoMouseOutcome::None
        ));
        assert!(ctrl.active_drag().is_none());

        // Drag event without prior Left down must be ignored.
        let ghost_drag = ctrl.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: grab_col + 8,
                row: grab_row,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert_eq!(ghost_drag, BentoMouseOutcome::None);

        // Right-button down must not start a divider drag.
        let right_down = ctrl.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column: grab_col,
                row: grab_row,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert_eq!(right_down, BentoMouseOutcome::None);

        // Proper Left down + Drag near center snap line snaps and shows tooltip.
        assert_eq!(
            ctrl.handle_mouse(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: grab_col,
                    row: grab_row,
                    modifiers: KeyModifiers::NONE,
                },
                area,
            ),
            BentoMouseOutcome::DragStart {
                node: div.node,
                axis: div.axis,
            }
        );
        let snap_lines = ctrl
            .freeform()
            .snap_lines(div.node, to_bento_rect(area), ctrl.gap());
        let snap_col = snap_lines[0].round() as u16;
        let upd = ctrl.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: snap_col + 1,
                row: grab_row,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert!(matches!(
            upd,
            BentoMouseOutcome::DragUpdate { snapped: true, .. }
        ));
        let tip = ctrl.active_drag().expect("active drag").tooltip_text();
        assert!(tip.contains('x') && tip.contains('%') && tip.contains("snap"));
        let dragging_term = render_to_terminal(&mut ctrl, &theme, area.width, area.height);
        let dragging_txt = buffer_text(dragging_term.backend().buffer());
        assert!(dragging_txt.contains('%') && dragging_txt.contains("snap"));

        // Alt bypasses snap and reports `free`.
        let free_upd = ctrl.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: 42,
                row: grab_row,
                modifiers: KeyModifiers::ALT,
            },
            area,
        );
        assert!(matches!(
            free_upd,
            BentoMouseOutcome::DragUpdate { snapped: false, .. }
        ));
        assert!(ctrl.active_drag().unwrap().tooltip_text().contains("free"));

        // Left release commits and clears active drag state.
        let end = ctrl.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 42,
                row: grab_row,
                modifiers: KeyModifiers::ALT,
            },
            area,
        );
        assert!(matches!(end, BentoMouseOutcome::DragEnd { .. }));
        assert!(ctrl.active_drag().is_none());
    }

    #[test]
    fn keyboard_divider_resize_and_directional_focus_work() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let mut ctrl = seeded_freeform(2);
        let area = Rect::new(0, 0, 140, 40);
        ctrl.freeform.focus("blk-01").expect("focus");
        render_to_terminal(&mut ctrl, &theme, area.width, area.height);

        let before = ctrl.last_hits().pane_rects()[0].1.width;
        assert!(ctrl.resize_focused_divider(FocusDirection::Right, 0.1));
        render_to_terminal(&mut ctrl, &theme, area.width, area.height);
        let after = ctrl.last_hits().pane_rects()[0].1.width;
        assert!(after > before);

        let moved = ctrl.focus_direction(FocusDirection::Right, area);
        assert_eq!(moved.as_deref(), Some("blk-02"));
        let back = ctrl.focus_direction(FocusDirection::Left, area);
        assert_eq!(back.as_deref(), Some("blk-01"));
    }

    #[test]
    fn preset_renders_all_five_kinds_across_breakpoints_with_overflow_dock() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        for kind in PresetKind::ALL {
            let mut ctrl = BentoController::new(PageViewMode::Preset, kind);
            let count = preset_slot_names(kind).len() + 2;
            for i in 1..=count {
                let id = format!("live-{i:02}");
                ctrl.register_slot(
                    BentoSlotRecord::new(&id, format!("Slot {i}"))
                        .with_status(StatusTone::Ok)
                        .with_generation(i as u64)
                        .with_lines([format!("running #{i}")]),
                );
            }
            for (w, h, want_bp) in [
                (72, 24, Breakpoint::Narrow),
                (80, 24, Breakpoint::Compact),
                (140, 40, Breakpoint::Standard),
                (220, 60, Breakpoint::Wide),
            ] {
                let term = render_to_terminal(&mut ctrl, &theme, w, h);
                let txt = buffer_text(term.backend().buffer());
                assert_eq!(ctrl.last_breakpoint(), want_bp);
                assert!(
                    txt.contains("Overflow ("),
                    "preset {} at {w}x{h} must display overflow dock",
                    kind.as_str()
                );
                assert!(
                    ctrl.overflow_dock().len() >= 2,
                    "preset {} at {w}x{h} must preserve unmapped slots",
                    kind.as_str()
                );
                assert!(!ctrl.last_hits().overflow_chips().is_empty());
            }
        }
    }

    #[test]
    fn zero_restart_mode_switching_preserves_all_slots_and_freeform_tree() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let mut ctrl = seeded_freeform(10);
        let saved_spec = ctrl.freeform().to_spec();
        let saved_gens: BTreeMap<String, u64> = ctrl
            .slots()
            .iter()
            .map(|(k, v)| (k.clone(), v.generation))
            .collect();

        // Switch Freeform -> Preset (Project has 7 slots -> 3 in overflow dock).
        let mapping = ctrl.switch_mode(PageViewMode::Preset);
        assert_eq!(ctrl.mode(), PageViewMode::Preset);
        assert_eq!(mapping.bound.len(), 7);
        assert_eq!(mapping.overflow.len(), 3);
        let preset_term = render_to_terminal(&mut ctrl, &theme, 140, 40);
        assert!(buffer_text(preset_term.backend().buffer()).contains("Overflow (3)"));

        // Switch Preset -> Dashboard.
        ctrl.switch_mode(PageViewMode::Dashboard);
        assert_eq!(ctrl.mode(), PageViewMode::Dashboard);
        let dash_term = render_to_terminal(&mut ctrl, &theme, 140, 40);
        assert!(buffer_text(dash_term.backend().buffer()).contains("live slots: 10"));

        // Switch Dashboard -> Freeform restores exact tree & generations.
        ctrl.switch_mode(PageViewMode::Freeform);
        assert_eq!(ctrl.mode(), PageViewMode::Freeform);
        assert_eq!(ctrl.freeform().to_spec(), saved_spec);
        let after_gens: BTreeMap<String, u64> = ctrl
            .slots()
            .iter()
            .map(|(k, v)| (k.clone(), v.generation))
            .collect();
        assert_eq!(saved_gens, after_gens);
        assert!(ctrl.slots().values().all(|r| r.alive));

        // BentoLayoutSpec round-trip stays valid.
        let spec = ctrl.to_spec().expect("valid spec");
        let hydrated = BentoController::from_spec(&spec).expect("hydrate");
        assert_eq!(hydrated.mode(), PageViewMode::Freeform);
        assert_eq!(hydrated.freeform().slots().len(), 10);
    }

    #[test]
    fn ascii_and_mono_modes_render_cleanly_at_narrow_and_tiny_sizes() {
        let mono = TuiTheme::new(ThemeMode::Light, ColorDepth::Mono);
        let mut ctrl = seeded_freeform(2);
        ctrl.set_unicode(false);
        let term = render_to_terminal(&mut ctrl, &mono, 80, 24);
        assert!(buffer_text(term.backend().buffer()).contains('+'));
        let _tiny = render_to_terminal(&mut ctrl, &mono, 0, 0);
        assert_eq!(ctrl.last_breakpoint(), Breakpoint::Zero);
    }

    #[test]
    fn custom_callback_widget_overflow_click_vertical_drag_and_keys() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let mut ctrl = seeded_freeform(2);
        ctrl.split_v("blk-03").expect("vertical split");
        let area = Rect::new(0, 0, 120, 36);

        // StatefulWidget BentoView renders cleanly.
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| frame.render_stateful_widget(BentoView::new(&theme), area, &mut ctrl))
            .unwrap();
        // Custom render_bento_with callback injects body text.
        terminal
            .draw(|frame| {
                render_bento_with(
                    &mut ctrl,
                    &theme,
                    area,
                    frame.buffer_mut(),
                    |rec, inner, th, _, buf| {
                        let tag = format!("cb:{}", rec.id);
                        write_span(buf, inner.x, inner.y, inner.right(), &tag, th.ok_style());
                    },
                );
            })
            .unwrap();
        assert!(buffer_text(terminal.backend().buffer()).contains("cb:blk-03"));

        // Moved after Down(Left) cancels stale grab without changing ratio.
        let vdiv = *ctrl
            .last_hits()
            .dividers()
            .iter()
            .find(|d| d.axis == Axis::Vertical)
            .expect("vertical divider");
        assert!(matches!(
            ctrl.handle_mouse(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: vdiv.gutter.x + 2,
                    row: vdiv.gutter.y,
                    modifiers: KeyModifiers::NONE,
                },
                area,
            ),
            BentoMouseOutcome::DragStart {
                axis: Axis::Vertical,
                ..
            }
        ));
        assert_eq!(
            ctrl.handle_mouse(
                MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: vdiv.gutter.x + 2,
                    row: vdiv.gutter.y + 4,
                    modifiers: KeyModifiers::NONE,
                },
                area,
            ),
            BentoMouseOutcome::Cancelled
        );
        assert!(ctrl.active_drag().is_none());

        // Keyboard controls: focus, magnify, balance, promote ephemeral, mode cycle.
        ctrl.set_ephemeral(BentoSlotRecord::new("temp", "Temp"))
            .unwrap();
        assert_eq!(
            ctrl.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), area),
            BentoKeyOutcome::EphemeralDismissed("temp".into())
        );
        ctrl.set_ephemeral(BentoSlotRecord::new("perm", "Perm"))
            .unwrap();
        assert_eq!(ctrl.promote_ephemeral(Direction::Right).unwrap(), "perm");
        assert!(ctrl.freeform().contains("perm"));
        assert!(matches!(
            ctrl.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT), area),
            BentoKeyOutcome::Magnified(true)
        ));
        assert!(matches!(
            ctrl.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT), area),
            BentoKeyOutcome::Magnified(false)
        ));
        assert_eq!(
            ctrl.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT), area),
            BentoKeyOutcome::Balanced
        );
        assert!(matches!(
            ctrl.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT), area),
            BentoKeyOutcome::Optimized { .. }
        ));
        assert_eq!(
            ctrl.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT), area),
            BentoKeyOutcome::ModeSwitched(PageViewMode::Preset)
        );

        // Overflow chip click returns FocusOverflow for parked live slot.
        for i in 4..=10 {
            ctrl.register_slot(BentoSlotRecord::new(
                format!("extra-{i}"),
                format!("Ex {i}"),
            ));
        }
        render_to_terminal(&mut ctrl, &theme, 140, 40);
        let (chip_id, chip_rect) = ctrl.last_hits().overflow_chips()[0].clone();
        assert_eq!(
            ctrl.handle_mouse(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: chip_rect.x,
                    row: chip_rect.y,
                    modifiers: KeyModifiers::NONE,
                },
                Rect::new(0, 0, 140, 40),
            ),
            BentoMouseOutcome::FocusOverflow(chip_id)
        );
    }
}
