//! Two-row Workspace / Page+Worktree chrome header mirroring `zenterm`'s
//! `TwoLayerTabBar`, with inline Unicode/CJK rename editing, exact mouse
//! hit-testing, and an explicit press+drag threshold guard.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::StatefulWidget;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::synergy::ConnectionPhase;
use crate::synergy::bento::{PageViewMode, PresetKind};
use crate::synergy::tokens::ColorDepth;
use crate::tui::theme::{BadgeKind, StatusTone, TuiTheme};

/// Minimum horizontal pointer displacement (cells) before a held left-button
/// press transitions into a tab drag.
pub const CHROME_DRAG_THRESHOLD_COLS: u16 = 2;

/// Layer-1 workspace pill descriptor (strictly transport-agnostic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChromeWorkspace {
    pub id: String,
    pub label: String,
    pub accent_index: usize,
    pub ssh_host: Option<String>,
    pub connection_phase: Option<ConnectionPhase>,
    pub env_tag: Option<String>,
    pub attention_count: usize,
    pub closable: bool,
}

impl ChromeWorkspace {
    pub fn local(id: impl Into<String>, label: impl Into<String>, accent_index: usize) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            accent_index,
            ssh_host: None,
            connection_phase: None,
            env_tag: None,
            attention_count: 0,
            closable: true,
        }
    }
}

/// Kind of Layer-2 page tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ChromePageKind {
    #[default]
    Main,
    Term,
    Worktree,
}

impl ChromePageKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Main => "Main",
            Self::Term => "Term",
            Self::Worktree => "Worktree",
        }
    }
}

/// Layer-2 page or worktree tab descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChromePage {
    pub id: String,
    pub label: String,
    pub kind: ChromePageKind,
    pub branch: Option<String>,
    pub dirty: bool,
    pub status: StatusTone,
    pub attention_count: usize,
    pub closable: bool,
}

impl ChromePage {
    pub fn main(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: ChromePageKind::Main,
            branch: None,
            dirty: false,
            status: StatusTone::Idle,
            attention_count: 0,
            closable: false,
        }
    }
}

/// Active layout mode chip rendered on Row 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChromeModeBadge {
    Freeform,
    Preset(PresetKind),
    Dag,
}

impl Default for ChromeModeBadge {
    fn default() -> Self {
        Self::Preset(PresetKind::Project)
    }
}

impl ChromeModeBadge {
    /// Convert platform [`PageViewMode`] and optional [`PresetKind`] into a chip badge.
    pub const fn from_page_view(mode: PageViewMode, preset: Option<PresetKind>) -> Self {
        match mode {
            PageViewMode::Freeform => Self::Freeform,
            PageViewMode::Preset => match preset {
                Some(kind) => Self::Preset(kind),
                None => Self::Preset(PresetKind::Project),
            },
            PageViewMode::Dashboard => Self::Dag,
        }
    }

    /// Bracketed uppercase display label for Row 2.
    pub fn label(self) -> String {
        match self {
            Self::Freeform => "[FREEFORM]".to_owned(),
            Self::Preset(kind) => format!("[PRESET:{}]", kind.as_str()),
            Self::Dag => "[DAG]".to_owned(),
        }
    }
}

/// Target of an active inline tab rename session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChromeRenameTarget {
    Workspace(usize),
    Page(usize),
}

/// Result of handling a key event inside [`ChromeRenameState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChromeRenameOutcome {
    Editing,
    Committed(String),
    ValidationError(String),
    Cancelled,
}

/// Inline tab rename editor with UTF-8 char-boundary cursor and display-width tracking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChromeRenameState {
    pub target: ChromeRenameTarget,
    pub original: String,
    pub buffer: String,
    cursor_byte: usize,
    pub error: Option<String>,
}

impl ChromeRenameState {
    pub fn new(target: ChromeRenameTarget, initial: impl Into<String>) -> Self {
        let buffer = initial.into();
        let cursor_byte = buffer.len();
        Self {
            target,
            original: buffer.clone(),
            buffer,
            cursor_byte,
            error: None,
        }
    }

    pub const fn cursor_byte(&self) -> usize {
        self.cursor_byte
    }

    pub fn cursor_display_width(&self) -> usize {
        UnicodeWidthStr::width(&self.buffer[..self.cursor_byte])
    }

    pub fn home(&mut self) {
        self.cursor_byte = 0;
    }

    pub fn end(&mut self) {
        self.cursor_byte = self.buffer.len();
    }

    pub fn move_left(&mut self) {
        if let Some((idx, _)) = self.buffer[..self.cursor_byte]
            .grapheme_indices(true)
            .next_back()
        {
            self.cursor_byte = idx;
        }
    }

    pub fn move_right(&mut self) {
        if let Some(g) = self.buffer[self.cursor_byte..].graphemes(true).next() {
            self.cursor_byte += g.len();
        }
    }

    pub fn insert_char(&mut self, ch: char) {
        if !ch.is_control() {
            self.buffer.insert(self.cursor_byte, ch);
            self.cursor_byte += ch.len_utf8();
            self.error = None;
        }
    }

    pub fn insert_str(&mut self, text: &str) {
        let filtered: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if !filtered.is_empty() {
            self.buffer.insert_str(self.cursor_byte, &filtered);
            self.cursor_byte += filtered.len();
            self.error = None;
        }
    }

    pub fn backspace(&mut self) {
        if let Some((idx, _)) = self.buffer[..self.cursor_byte]
            .grapheme_indices(true)
            .next_back()
        {
            self.buffer.drain(idx..self.cursor_byte);
            self.cursor_byte = idx;
            self.error = None;
        }
    }

    pub fn delete(&mut self) {
        if let Some(g) = self.buffer[self.cursor_byte..].graphemes(true).next() {
            let end = self.cursor_byte + g.len();
            self.buffer.drain(self.cursor_byte..end);
            self.error = None;
        }
    }

    /// Validate trimmed input against sibling tab names (case-insensitive).
    pub fn validate(&mut self, sibling_names: &[&str]) -> Result<String, String> {
        let trimmed = self.buffer.trim();
        if trimmed.is_empty() {
            let msg = "Name cannot be empty".to_owned();
            self.error = Some(msg.clone());
            return Err(msg);
        }
        let lower = trimmed.to_lowercase();
        if sibling_names
            .iter()
            .any(|s| s.trim().to_lowercase() == lower)
        {
            let msg = format!("Duplicate name: {trimmed}");
            self.error = Some(msg.clone());
            return Err(msg);
        }
        self.error = None;
        Ok(trimmed.to_owned())
    }

    pub fn handle_key(&mut self, key: KeyEvent, sibling_names: &[&str]) -> ChromeRenameOutcome {
        match key.code {
            KeyCode::Esc => return ChromeRenameOutcome::Cancelled,
            KeyCode::Enter => {
                return match self.validate(sibling_names) {
                    Ok(name) => ChromeRenameOutcome::Committed(name),
                    Err(msg) => ChromeRenameOutcome::ValidationError(msg),
                };
            }
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert_char(ch);
            }
            _ => {}
        }
        ChromeRenameOutcome::Editing
    }
}

/// Interactive hit target inside the 2-row chrome bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChromeHitTarget {
    WorkspaceTab(usize),
    CloseWorkspace(usize),
    AddWorkspace,
    PageTab(usize),
    ClosePage(usize),
    AddPage,
    ModeChip,
}

impl ChromeHitTarget {
    pub const fn is_draggable(self) -> bool {
        matches!(self, Self::WorkspaceTab(_) | Self::PageTab(_))
    }
}

/// Single rendered cell hitbox inside the chrome header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChromeHitBox {
    pub target: ChromeHitTarget,
    pub col: u16,
    pub row: u16,
    pub width: u16,
}

impl ChromeHitBox {
    pub const fn contains(self, col: u16, row: u16) -> bool {
        self.row == row && col >= self.col && col < self.col.saturating_add(self.width)
    }
}

/// Collected hitboxes for the most recently rendered chrome frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChromeHitMap {
    boxes: Vec<ChromeHitBox>,
    /// Terminal cursor coordinates `(col, row)` for an active inline rename.
    pub rename_cursor_pos: Option<(u16, u16)>,
    /// Anchor column for the tab currently being renamed.
    pub rename_anchor_col: Option<u16>,
}

impl ChromeHitMap {
    pub fn clear(&mut self) {
        self.boxes.clear();
        self.rename_cursor_pos = None;
        self.rename_anchor_col = None;
    }

    pub fn push(&mut self, target: ChromeHitTarget, col: u16, row: u16, width: u16) {
        if width > 0 {
            self.boxes.push(ChromeHitBox {
                target,
                col,
                row,
                width,
            });
        }
    }

    /// Return the topmost target containing `(col, row)` (child close buttons
    /// pushed after parent tabs always win).
    pub fn hit_test(&self, col: u16, row: u16) -> Option<ChromeHitTarget> {
        self.boxes
            .iter()
            .rev()
            .find(|b| b.contains(col, row))
            .map(|b| b.target)
    }

    pub fn find(&self, target: ChromeHitTarget) -> Option<ChromeHitBox> {
        self.boxes.iter().find(|b| b.target == target).copied()
    }

    pub fn boxes(&self) -> &[ChromeHitBox] {
        &self.boxes
    }
}

/// High-level pointer outcome produced by [`ChromeDragState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromeMouseOutcome {
    None,
    Hover(Option<ChromeHitTarget>),
    Click(ChromeHitTarget),
    DragStart {
        source: ChromeHitTarget,
        col: u16,
        row: u16,
    },
    DragMove {
        source: ChromeHitTarget,
        over: Option<ChromeHitTarget>,
        col: u16,
        row: u16,
    },
    DragDrop {
        source: ChromeHitTarget,
        over: Option<ChromeHitTarget>,
    },
    Cancelled,
}

/// Click-vs-drag guard enforcing `>= 2` horizontal cells and held left button.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChromeDragState {
    pressed_target: Option<ChromeHitTarget>,
    origin: Option<(u16, u16)>,
    current: Option<(u16, u16)>,
    button_held: bool,
    dragging: bool,
}

impl ChromeDragState {
    pub const fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub const fn dragging_target(&self) -> Option<ChromeHitTarget> {
        if self.dragging {
            self.pressed_target
        } else {
            None
        }
    }

    pub fn cancel(&mut self) {
        *self = Self::default();
    }

    pub fn on_mouse_down(
        &mut self,
        button: MouseButton,
        col: u16,
        row: u16,
        hit_map: &ChromeHitMap,
    ) -> ChromeMouseOutcome {
        if button != MouseButton::Left {
            return ChromeMouseOutcome::None;
        }
        let target = hit_map.hit_test(col, row);
        self.pressed_target = target;
        self.origin = target.map(|_| (col, row));
        self.current = self.origin;
        self.button_held = target.is_some();
        self.dragging = false;
        ChromeMouseOutcome::None
    }

    pub fn on_mouse_drag(
        &mut self,
        button: MouseButton,
        col: u16,
        row: u16,
        hit_map: &ChromeHitMap,
    ) -> ChromeMouseOutcome {
        if button != MouseButton::Left || !self.button_held {
            return ChromeMouseOutcome::None;
        }
        let (Some(source), Some((ox, oy))) = (self.pressed_target, self.origin) else {
            return ChromeMouseOutcome::None;
        };
        if !source.is_draggable() {
            return ChromeMouseOutcome::None;
        }
        self.current = Some((col, row));
        if !self.dragging {
            let dx = (i32::from(col) - i32::from(ox)).abs();
            let dy = (i32::from(row) - i32::from(oy)).abs();
            if dx >= i32::from(CHROME_DRAG_THRESHOLD_COLS) && dx >= dy {
                self.dragging = true;
                return ChromeMouseOutcome::DragStart { source, col, row };
            }
            return ChromeMouseOutcome::None;
        }
        ChromeMouseOutcome::DragMove {
            source,
            over: hit_map.hit_test(col, row),
            col,
            row,
        }
    }

    pub fn on_mouse_up(
        &mut self,
        button: MouseButton,
        col: u16,
        row: u16,
        hit_map: &ChromeHitMap,
    ) -> ChromeMouseOutcome {
        if button != MouseButton::Left {
            return ChromeMouseOutcome::None;
        }
        let (was_dragging, pressed, was_held) =
            (self.dragging, self.pressed_target, self.button_held);
        self.cancel();
        let Some(source) = pressed.filter(|_| was_held) else {
            return ChromeMouseOutcome::None;
        };
        if was_dragging {
            ChromeMouseOutcome::DragDrop {
                source,
                over: hit_map.hit_test(col, row),
            }
        } else if hit_map.hit_test(col, row) == Some(source) {
            ChromeMouseOutcome::Click(source)
        } else {
            ChromeMouseOutcome::Cancelled
        }
    }

    pub fn on_mouse_event(
        &mut self,
        event: MouseEvent,
        hit_map: &ChromeHitMap,
    ) -> ChromeMouseOutcome {
        match event.kind {
            MouseEventKind::Down(b) => self.on_mouse_down(b, event.column, event.row, hit_map),
            MouseEventKind::Drag(b) => self.on_mouse_drag(b, event.column, event.row, hit_map),
            MouseEventKind::Up(b) => self.on_mouse_up(b, event.column, event.row, hit_map),
            MouseEventKind::Moved => {
                ChromeMouseOutcome::Hover(hit_map.hit_test(event.column, event.row))
            }
            _ => ChromeMouseOutcome::None,
        }
    }
}

/// Complete state needed to render the 2-row L1/L2 chrome bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChromeState {
    pub workspaces: Vec<ChromeWorkspace>,
    pub active_workspace: usize,
    pub pages: Vec<ChromePage>,
    pub active_page: usize,
    pub mode: ChromeModeBadge,
    pub cwd: String,
    pub hovered: Option<ChromeHitTarget>,
    pub rename: Option<ChromeRenameState>,
    pub drag: ChromeDragState,
    pub unicode: bool,
}

impl Default for ChromeState {
    fn default() -> Self {
        Self {
            workspaces: Vec::new(),
            active_workspace: 0,
            pages: Vec::new(),
            active_page: 0,
            mode: ChromeModeBadge::default(),
            cwd: String::new(),
            hovered: None,
            rename: None,
            drag: ChromeDragState::default(),
            unicode: true,
        }
    }
}

impl ChromeState {
    /// Height needed to render the chrome header (`3` while showing a rename
    /// validation error beneath the active tab, otherwise `2`).
    pub fn desired_height(&self) -> u16 {
        if self.rename_error().is_some() { 3 } else { 2 }
    }

    pub fn rename_error(&self) -> Option<&str> {
        self.rename.as_ref().and_then(|r| r.error.as_deref())
    }

    pub fn start_rename(&mut self, target: ChromeRenameTarget) -> bool {
        let initial = match target {
            ChromeRenameTarget::Workspace(idx) => self.workspaces.get(idx).map(|w| w.label.clone()),
            ChromeRenameTarget::Page(idx) => self.pages.get(idx).map(|p| p.label.clone()),
        };
        if let Some(name) = initial {
            self.rename = Some(ChromeRenameState::new(target, name));
            true
        } else {
            false
        }
    }

    pub fn handle_rename_key(&mut self, key: KeyEvent) -> Option<ChromeRenameOutcome> {
        let target = self.rename.as_ref()?.target;
        let siblings: Vec<String> = match target {
            ChromeRenameTarget::Workspace(idx) => self
                .workspaces
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != idx)
                .map(|(_, w)| w.label.clone())
                .collect(),
            ChromeRenameTarget::Page(idx) => self
                .pages
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != idx)
                .map(|(_, p)| p.label.clone())
                .collect(),
        };
        let refs: Vec<&str> = siblings.iter().map(String::as_str).collect();
        let outcome = self.rename.as_mut()?.handle_key(key, &refs);
        match &outcome {
            ChromeRenameOutcome::Committed(new_name) => {
                match target {
                    ChromeRenameTarget::Workspace(idx) => {
                        if let Some(ws) = self.workspaces.get_mut(idx) {
                            ws.label = new_name.clone();
                        }
                    }
                    ChromeRenameTarget::Page(idx) => {
                        if let Some(page) = self.pages.get_mut(idx) {
                            page.label = new_name.clone();
                        }
                    }
                }
                self.rename = None;
            }
            ChromeRenameOutcome::Cancelled => self.rename = None,
            ChromeRenameOutcome::Editing | ChromeRenameOutcome::ValidationError(_) => {}
        }
        Some(outcome)
    }
}

/// Ratatui [`StatefulWidget`] wrapper around [`render_chrome`].
pub struct ChromeBar<'a> {
    state: &'a ChromeState,
    theme: &'a TuiTheme,
}

impl<'a> ChromeBar<'a> {
    pub const fn new(state: &'a ChromeState, theme: &'a TuiTheme) -> Self {
        Self { state, theme }
    }
}

impl StatefulWidget for ChromeBar<'_> {
    type State = ChromeHitMap;

    fn render(self, area: Rect, buf: &mut Buffer, hit_map: &mut Self::State) {
        render_chrome(self.state, self.theme, area, buf, hit_map);
    }
}

/// Truncate `text` from the right within `max_width` display columns.
pub fn truncate_end_width(text: &str, max_width: usize, unicode: bool) -> String {
    truncate_width(text, max_width, unicode, false)
}

/// Truncate `text` from the left (preserving trailing basename) within `max_width`.
pub fn truncate_start_width(text: &str, max_width: usize, unicode: bool) -> String {
    truncate_width(text, max_width, unicode, true)
}

fn truncate_width(text: &str, max_width: usize, unicode: bool, from_start: bool) -> String {
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_owned();
    }
    let ellipsis = if unicode { "…" } else { "." };
    let ellipsis_w = UnicodeWidthStr::width(ellipsis);
    if max_width <= ellipsis_w {
        return ellipsis.chars().take(max_width).collect();
    }
    let limit = max_width - ellipsis_w;
    let mut kept = Vec::new();
    let mut used = 0usize;
    let iter: Box<dyn Iterator<Item = &str>> = if from_start {
        Box::new(text.graphemes(true).rev())
    } else {
        Box::new(text.graphemes(true))
    };
    for g in iter {
        let gw = UnicodeWidthStr::width(g);
        if used + gw > limit {
            break;
        }
        kept.push(g);
        used += gw;
    }
    if from_start {
        kept.reverse();
    }
    let mut out = String::with_capacity(ellipsis.len() + used);
    if from_start {
        out.push_str(ellipsis);
    }
    for g in kept {
        out.push_str(g);
    }
    if !from_start {
        out.push_str(ellipsis);
    }
    out
}

/// Render the 2-row L1/L2 chrome bar (and optional Row-3 rename validation error)
/// into `buf`, updating `hit_map` with exact cell coordinates.
pub fn render_chrome(
    state: &ChromeState,
    theme: &TuiTheme,
    area: Rect,
    buf: &mut Buffer,
    hit_map: &mut ChromeHitMap,
) {
    hit_map.clear();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let right = area.x.saturating_add(area.width);
    fill_row(buf, area.x, area.y, area.width, theme.rail_style());
    let active_ws_col = render_row1_workspaces(state, theme, area, right, buf, hit_map);

    if area.height >= 2 {
        fill_row(buf, area.x, area.y + 1, area.width, theme.l2_style());
        render_row2_pages(state, theme, area, right, active_ws_col, buf, hit_map);
    }

    if area.height >= 3
        && let Some(err) = state.rename_error()
    {
        fill_row(buf, area.x, area.y + 2, area.width, theme.l2_style());
        let anchor = hit_map.rename_anchor_col.unwrap_or(area.x);
        let msg = truncate_end_width(
            &format!("! {err}"),
            usize::from(right.saturating_sub(anchor)),
            state.unicode,
        );
        let mut w = RowWriter::new(buf, anchor, area.y + 2, right);
        w.put(&msg, theme.badge_style(BadgeKind::Error));
    }
}

struct RowWriter<'a> {
    buf: &'a mut Buffer,
    x: u16,
    y: u16,
    right: u16,
}

impl<'a> RowWriter<'a> {
    fn new(buf: &'a mut Buffer, x: u16, y: u16, right: u16) -> Self {
        Self { buf, x, y, right }
    }

    fn rem(&self) -> usize {
        usize::from(self.right.saturating_sub(self.x))
    }

    fn put(&mut self, text: &str, style: Style) -> u16 {
        let start = self.x;
        for g in text.graphemes(true) {
            let gw = UnicodeWidthStr::width(g);
            if gw == 0 {
                continue;
            }
            if self.x.saturating_add(gw as u16) > self.right {
                break;
            }
            if let Some(cell) = self.buf.cell_mut((self.x, self.y)) {
                cell.set_symbol(g);
                cell.set_style(style);
            }
            for pad in 1..gw {
                if let Some(cell) = self.buf.cell_mut((self.x + pad as u16, self.y)) {
                    cell.set_symbol("");
                    cell.set_style(style);
                }
            }
            self.x = self.x.saturating_add(gw as u16);
        }
        start
    }

    fn badge(&mut self, text: &str, base: Style, style: Style) {
        if self.rem() > UnicodeWidthStr::width(text) {
            self.put(" ", base);
            self.put(text, style);
        }
    }
}

fn render_row1_workspaces(
    state: &ChromeState,
    theme: &TuiTheme,
    area: Rect,
    right: u16,
    buf: &mut Buffer,
    hit_map: &mut ChromeHitMap,
) -> u16 {
    let y = area.y;
    let add_label = if area.width >= 20 { " [+] " } else { "[+]" };
    let add_w = UnicodeWidthStr::width(add_label) as u16;
    let tab_limit = right.saturating_sub(add_w.saturating_add(1));
    let mut w = RowWriter::new(buf, area.x.saturating_add(1).min(right), y, tab_limit);
    let mut active_col = area.x;
    let dot = if state.unicode { "●" } else { "*" };

    for (idx, ws) in state.workspaces.iter().enumerate() {
        if w.rem() < 4 {
            break;
        }
        let active = idx == state.active_workspace;
        let hovered = state.hovered == Some(ChromeHitTarget::WorkspaceTab(idx));
        let dragged = state.drag.dragging_target() == Some(ChromeHitTarget::WorkspaceTab(idx));
        if active {
            active_col = w.x;
        }
        let start_x = w.x;
        let mut base = theme.tab_style(active, hovered);
        if !active && !hovered && theme.depth() != ColorDepth::Mono {
            base = base.bg(theme.resolve_color(theme.tokens().bg_rail));
        }
        if dragged {
            base = base.add_modifier(Modifier::ITALIC | Modifier::UNDERLINED);
        }

        w.put(" ", base);
        w.put(dot, base.fg(theme.accent_color(ws.accent_index)));
        w.put(" ", base);

        let renaming = state
            .rename
            .as_ref()
            .filter(|r| r.target == ChromeRenameTarget::Workspace(idx));
        let tail = workspace_tail_width(ws, area.width);
        let budget = w.rem().saturating_sub(tail).clamp(4, 22).min(w.rem());
        put_rename_or_label(
            &mut w,
            renaming,
            &ws.label,
            budget,
            24,
            state.unicode,
            base,
            theme,
            start_x,
            hit_map,
        );

        if let Some(host) = ws.ssh_host.as_deref() {
            let pill = format_ssh_pill(host, area.width >= 100);
            w.badge(&pill, base, ssh_badge_style(theme, ws.connection_phase));
        }
        if let Some(env) = ws.env_tag.as_deref() {
            let pill = format!(" {} ", truncate_end_width(env, 10, state.unicode));
            w.badge(&pill, base, theme.badge_style(BadgeKind::Env));
        }
        if ws.attention_count > 0 {
            w.badge(
                &format!("!{}", ws.attention_count),
                base,
                theme.badge_style(BadgeKind::Attention),
            );
        }
        let close_box = put_close_btn(
            &mut w,
            ws.closable,
            state.unicode,
            state.hovered == Some(ChromeHitTarget::CloseWorkspace(idx)),
            base,
            theme,
        );
        w.put(" ", base);
        hit_map.push(
            ChromeHitTarget::WorkspaceTab(idx),
            start_x,
            y,
            w.x.saturating_sub(start_x),
        );
        if let Some((cx, cw)) = close_box {
            hit_map.push(ChromeHitTarget::CloseWorkspace(idx), cx, y, cw);
        }
        w.x = w.x.saturating_add(1);
    }

    let add_x = w.x.min(right.saturating_sub(add_w));
    if add_x.saturating_add(add_w) <= right {
        let style = if state.hovered == Some(ChromeHitTarget::AddWorkspace) {
            theme.hover_style().add_modifier(Modifier::BOLD)
        } else {
            theme.badge_style(BadgeKind::Action)
        };
        let mut aw = RowWriter::new(buf, add_x, y, right);
        aw.put(add_label, style);
        hit_map.push(
            ChromeHitTarget::AddWorkspace,
            add_x,
            y,
            aw.x.saturating_sub(add_x),
        );
    }
    active_col
}

fn render_row2_pages(
    state: &ChromeState,
    theme: &TuiTheme,
    area: Rect,
    right: u16,
    active_ws_col: u16,
    buf: &mut Buffer,
    hit_map: &mut ChromeHitMap,
) {
    let y = area.y + 1;
    let connector = if state.unicode { "└ " } else { "\\ " };
    let conn_w = UnicodeWidthStr::width(connector) as u16;

    // Reserve right-aligned mode chip and CWD chip first.
    let mode_text = format!(" {} ", state.mode.label());
    let mode_w = UnicodeWidthStr::width(mode_text.as_str()) as u16;
    let mode_x = right.saturating_sub(mode_w);
    let mode_style = if state.hovered == Some(ChromeHitTarget::ModeChip) {
        theme
            .badge_style(BadgeKind::Mode)
            .add_modifier(Modifier::UNDERLINED)
    } else {
        theme.badge_style(BadgeKind::Mode)
    };
    if mode_x >= area.x {
        let mut mw = RowWriter::new(buf, mode_x, y, right);
        mw.put(&mode_text, mode_style);
        hit_map.push(
            ChromeHitTarget::ModeChip,
            mode_x,
            y,
            mw.x.saturating_sub(mode_x),
        );
    }

    let mut tabs_right = mode_x.saturating_sub(1);
    if !state.cwd.is_empty() && area.width >= 60 {
        let budget = usize::from(area.width / 3)
            .clamp(10, 32)
            .min(usize::from(tabs_right.saturating_sub(area.x + 24)));
        if budget >= 8 {
            let cwd_text = format!(
                " {} ",
                truncate_start_width(&state.cwd, budget, state.unicode)
            );
            let cwd_w = UnicodeWidthStr::width(cwd_text.as_str()) as u16;
            if cwd_w <= tabs_right.saturating_sub(area.x) {
                let cwd_x = tabs_right.saturating_sub(cwd_w);
                let mut cw = RowWriter::new(buf, cwd_x, y, tabs_right);
                cw.put(&cwd_text, theme.badge_style(BadgeKind::Cwd));
                tabs_right = cwd_x.saturating_sub(1);
            }
        }
    }

    let max_indent = area.x.saturating_add(area.width / 3);
    let conn_x = active_ws_col
        .min(max_indent)
        .min(tabs_right.saturating_sub(conn_w));
    let mut w = RowWriter::new(buf, conn_x, y, tabs_right);
    w.put(connector, theme.connector_style());

    let dot = if state.unicode { "●" } else { "*" };
    let branch_glyph = if state.unicode { "⎇ " } else { "br:" };
    let dirty_glyph = if state.unicode { "•" } else { "*" };

    for (idx, page) in state.pages.iter().enumerate() {
        if w.rem() < 4 {
            break;
        }
        let active = idx == state.active_page;
        let hovered = state.hovered == Some(ChromeHitTarget::PageTab(idx));
        let dragged = state.drag.dragging_target() == Some(ChromeHitTarget::PageTab(idx));
        let start_x = w.x;
        let mut base = theme.tab_style(active, hovered);
        if dragged {
            base = base.add_modifier(Modifier::ITALIC | Modifier::UNDERLINED);
        }

        w.put(" ", base);
        w.put(
            status_dot(page.status, state.unicode, dot),
            base.patch(theme.status_style(page.status)),
        );
        w.put(" ", base);

        let renaming = state
            .rename
            .as_ref()
            .filter(|r| r.target == ChromeRenameTarget::Page(idx));
        let label_src = if page.label.is_empty() {
            page.kind.label()
        } else {
            page.label.as_str()
        };
        let budget = w.rem().clamp(3, 18);
        put_rename_or_label(
            &mut w,
            renaming,
            label_src,
            budget,
            22,
            state.unicode,
            base,
            theme,
            start_x,
            hit_map,
        );

        if let Some(branch) = page.branch.as_deref() {
            let br_text = truncate_end_width(branch, 16, state.unicode);
            let br_total = UnicodeWidthStr::width(branch_glyph)
                + UnicodeWidthStr::width(br_text.as_str())
                + usize::from(page.dirty);
            if w.rem() > br_total {
                let br_style = theme.badge_style(BadgeKind::Branch);
                w.put(" ", base);
                w.put(branch_glyph, br_style);
                w.put(&br_text, br_style);
                if page.dirty {
                    w.put(dirty_glyph, theme.badge_style(BadgeKind::BranchDirty));
                }
            }
        }
        if page.attention_count > 0 {
            w.badge(
                &format!("!{}", page.attention_count),
                base,
                theme.badge_style(BadgeKind::Attention),
            );
        }
        let close_box = put_close_btn(
            &mut w,
            page.closable,
            state.unicode,
            state.hovered == Some(ChromeHitTarget::ClosePage(idx)),
            base,
            theme,
        );
        w.put(" ", base);
        hit_map.push(
            ChromeHitTarget::PageTab(idx),
            start_x,
            y,
            w.x.saturating_sub(start_x),
        );
        if let Some((cx, cw)) = close_box {
            hit_map.push(ChromeHitTarget::ClosePage(idx), cx, y, cw);
        }
        w.x = w.x.saturating_add(1);
    }

    if w.rem() >= 3 {
        let style = if state.hovered == Some(ChromeHitTarget::AddPage) {
            theme.hover_style().add_modifier(Modifier::BOLD)
        } else {
            theme.badge_style(BadgeKind::Action)
        };
        let add_x = w.put("[+]", style);
        hit_map.push(
            ChromeHitTarget::AddPage,
            add_x,
            y,
            w.x.saturating_sub(add_x),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn put_rename_or_label(
    w: &mut RowWriter<'_>,
    renaming: Option<&ChromeRenameState>,
    fallback: &str,
    label_budget: usize,
    rename_max: usize,
    unicode: bool,
    base: Style,
    theme: &TuiTheme,
    anchor_x: u16,
    hit_map: &mut ChromeHitMap,
) {
    if let Some(rename) = renaming {
        hit_map.rename_anchor_col = Some(anchor_x);
        let max_w = w.rem().clamp(1, rename_max);
        let (shown, cursor_off) = slice_rename_window(rename, max_w, unicode);
        let text_start = w.put(&shown, theme.rename_input_style());
        let cursor_x = text_start
            .saturating_add(cursor_off as u16)
            .min(w.right.saturating_sub(1));
        hit_map.rename_cursor_pos = Some((cursor_x, w.y));
    } else {
        let label = truncate_end_width(fallback, label_budget, unicode);
        w.put(&label, base);
    }
}

fn put_close_btn(
    w: &mut RowWriter<'_>,
    closable: bool,
    unicode: bool,
    hovered: bool,
    base: Style,
    theme: &TuiTheme,
) -> Option<(u16, u16)> {
    if !closable || w.rem() < 2 {
        return None;
    }
    w.put(" ", base);
    let glyph = if unicode { "×" } else { "x" };
    let style = if hovered {
        theme.badge_style(BadgeKind::Error)
    } else {
        base.fg(theme.resolve_color(theme.tokens().text_muted))
    };
    let cx = w.put(glyph, style);
    Some((cx, w.x.saturating_sub(cx)))
}

fn workspace_tail_width(ws: &ChromeWorkspace, area_width: u16) -> usize {
    let mut w = 1usize;
    if let Some(host) = ws.ssh_host.as_deref() {
        w += 1 + UnicodeWidthStr::width(format_ssh_pill(host, area_width >= 100).as_str());
    }
    if let Some(env) = ws.env_tag.as_deref() {
        w += 3 + UnicodeWidthStr::width(env).min(10);
    }
    if ws.attention_count > 0 {
        w += 2 + ws.attention_count.to_string().len();
    }
    if ws.closable {
        w += 2;
    }
    w
}

fn format_ssh_pill(host: &str, show_host: bool) -> String {
    if show_host && !host.is_empty() {
        format!(" ssh:{} ", truncate_end_width(host, 14, true))
    } else {
        " ssh ".to_owned()
    }
}

fn ssh_badge_style(theme: &TuiTheme, phase: Option<ConnectionPhase>) -> Style {
    match phase {
        Some(ConnectionPhase::Reconnecting { .. } | ConnectionPhase::HostKeyPrompt) => {
            theme.badge_style(BadgeKind::Warn)
        }
        Some(ConnectionPhase::Failed | ConnectionPhase::Disconnected) => {
            theme.badge_style(BadgeKind::Error)
        }
        Some(ConnectionPhase::Connected) => theme.badge_style(BadgeKind::Ok),
        Some(ConnectionPhase::Connecting | ConnectionPhase::Handshaking) | None => {
            theme.badge_style(BadgeKind::Ssh)
        }
    }
}

fn status_dot(status: StatusTone, unicode: bool, default_dot: &'static str) -> &'static str {
    if !unicode {
        return match status {
            StatusTone::Running | StatusTone::Reconnecting => "~",
            StatusTone::WaitingApproval | StatusTone::Warn => "!",
            StatusTone::Error | StatusTone::Disconnected => "x",
            StatusTone::Idle | StatusTone::Ok | StatusTone::Info => default_dot,
        };
    }
    match status {
        StatusTone::Running | StatusTone::Reconnecting => "◐",
        StatusTone::WaitingApproval => "◆",
        StatusTone::Error => "×",
        StatusTone::Disconnected => "○",
        StatusTone::Idle | StatusTone::Ok | StatusTone::Info | StatusTone::Warn => default_dot,
    }
}

fn slice_rename_window(
    rename: &ChromeRenameState,
    max_width: usize,
    unicode: bool,
) -> (String, usize) {
    let cursor_w = rename.cursor_display_width();
    if UnicodeWidthStr::width(rename.buffer.as_str()) <= max_width {
        (rename.buffer.clone(), cursor_w)
    } else if cursor_w < max_width {
        (
            truncate_end_width(&rename.buffer, max_width, unicode),
            cursor_w,
        )
    } else {
        let before = truncate_start_width(&rename.buffer[..rename.cursor_byte], max_width, unicode);
        let off = UnicodeWidthStr::width(before.as_str());
        (before, off)
    }
}

fn fill_row(buf: &mut Buffer, x: u16, y: u16, width: u16, style: Style) {
    for col in x..x.saturating_add(width) {
        if let Some(cell) = buf.cell_mut((col, y)) {
            cell.set_symbol(" ");
            cell.set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synergy::tokens::ThemeMode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    fn sample_state() -> ChromeState {
        let mut ws1 = ChromeWorkspace::local("ws-1", "zenpi", 0);
        ws1.env_tag = Some("DEV".to_owned());
        ws1.attention_count = 2;
        ws1.closable = false;

        let mut ws2 = ChromeWorkspace::local("ws-2", "prod-node", 1);
        ws2.ssh_host = Some("gpu-01".to_owned());
        ws2.connection_phase = Some(ConnectionPhase::Connected);

        let mut p1 = ChromePage::main("pg-1", "Main");
        p1.branch = Some("feat/synergy".to_owned());
        p1.dirty = true;
        p1.status = StatusTone::Running;

        let mut p2 = ChromePage::main("pg-2", "Term");
        p2.kind = ChromePageKind::Term;
        p2.status = StatusTone::Ok;
        p2.closable = true;

        ChromeState {
            workspaces: vec![ws1, ws2],
            active_workspace: 0,
            pages: vec![p1, p2],
            active_page: 0,
            mode: ChromeModeBadge::Preset(PresetKind::Project),
            cwd: "/Users/dev/GitHub/zenpi".to_owned(),
            ..ChromeState::default()
        }
    }

    fn row_text(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .filter_map(|x| Some(buf[(x, y)].symbol()).filter(|s| !s.is_empty()))
            .collect()
    }

    fn draw_chrome(
        state: &ChromeState,
        theme: &TuiTheme,
        w: u16,
        h: u16,
    ) -> (Buffer, ChromeHitMap) {
        let mut hit_map = ChromeHitMap::default();
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| {
                f.render_stateful_widget(
                    ChromeBar::new(state, theme),
                    Rect::new(0, 0, w, state.desired_height().min(h)),
                    &mut hit_map,
                );
            })
            .unwrap();
        (terminal.backend().buffer().clone(), hit_map)
    }

    #[test]
    fn renders_dark_and_light_truecolor_and_ansi256_at_80x24_and_140x40() {
        for (w, h) in [(80, 24), (140, 40)] {
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                for depth in [ColorDepth::TrueColor, ColorDepth::Ansi256] {
                    let (buf, hit_map) =
                        draw_chrome(&sample_state(), &TuiTheme::new(mode, depth), w, h);
                    let (r0, r1) = (row_text(&buf, 0), row_text(&buf, 1));
                    for needle in ["●", "zenpi", "DEV", "!2", "ssh", "[+]"] {
                        assert!(r0.contains(needle), "missing {needle} in row 0: {r0}");
                    }
                    for needle in ["└", "⎇ feat/synergy•", "[PRESET:project]", "zenpi"] {
                        assert!(r1.contains(needle), "missing {needle} in row 1: {r1}");
                    }
                    assert_eq!(
                        matches!(buf[(0, 0)].bg, Color::Rgb(_, _, _)),
                        depth == ColorDepth::TrueColor
                    );
                    assert!(hit_map.find(ChromeHitTarget::WorkspaceTab(0)).is_some());
                    assert!(hit_map.find(ChromeHitTarget::AddWorkspace).is_some());
                    assert!(hit_map.find(ChromeHitTarget::ModeChip).is_some());
                }
            }
        }
    }

    #[test]
    fn cjk_truncation_respects_display_width_and_never_panics() {
        let mut state = sample_state();
        state.workspaces[0].label = "超长中文工作区名称项目".to_owned();
        state.cwd = "/Users/开发/仓库/深度目录/zenpi中文".to_owned();
        state.mode = ChromeModeBadge::Dag;
        let (buf, _) = draw_chrome(
            &state,
            &TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor),
            80,
            24,
        );
        assert!(row_text(&buf, 1).contains("[DAG]"));
        assert!(
            UnicodeWidthStr::width(truncate_end_width("超长中文工作区", 7, true).as_str()) <= 7
        );
        let left = truncate_start_width("/a/b/中文目录名", 8, true);
        assert!(UnicodeWidthStr::width(left.as_str()) <= 8 && left.starts_with('…'));
    }

    #[test]
    fn inline_rename_handles_cjk_cursor_esc_and_validation_error() {
        let mut state = sample_state();
        assert!(state.start_rename(ChromeRenameTarget::Workspace(0)));
        let r = state.rename.as_mut().unwrap();
        r.home();
        r.insert_str("核心");
        assert_eq!(r.cursor_display_width(), 4);
        r.move_left();
        assert_eq!(r.cursor_display_width(), 2);
        r.delete();
        assert_eq!(r.buffer, "核zenpi");
        r.end();
        r.backspace();
        assert_eq!(r.buffer, "核zenp");

        state.rename.as_mut().unwrap().buffer = "PROD-NODE".to_owned();
        let dup = state.handle_rename_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(dup, Some(ChromeRenameOutcome::ValidationError(_))));
        assert_eq!(state.desired_height(), 3);
        let (buf, hit_map) = draw_chrome(
            &state,
            &TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor),
            100,
            24,
        );
        assert!(row_text(&buf, 2).contains("Duplicate name"));
        assert!(hit_map.rename_cursor_pos.is_some());

        state.rename.as_mut().unwrap().buffer = "   ".to_owned();
        assert!(matches!(
            state.handle_rename_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(ChromeRenameOutcome::ValidationError(_))
        ));
        assert_eq!(
            state.handle_rename_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Some(ChromeRenameOutcome::Cancelled)
        );
        assert_eq!(state.workspaces[0].label, "zenpi");
        assert_eq!(state.desired_height(), 2);

        assert!(state.start_rename(ChromeRenameTarget::Page(0)));
        state.rename.as_mut().unwrap().buffer = "Overview".to_owned();
        assert_eq!(
            state.handle_rename_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(ChromeRenameOutcome::Committed("Overview".to_owned()))
        );
        assert_eq!(state.pages[0].label, "Overview");
    }

    #[test]
    fn mouse_hit_map_and_click_vs_drag_threshold_guard() {
        let (_, hit_map) = draw_chrome(
            &sample_state(),
            &TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor),
            120,
            24,
        );
        let ws1 = hit_map.find(ChromeHitTarget::WorkspaceTab(1)).unwrap();
        let close1 = hit_map.find(ChromeHitTarget::CloseWorkspace(1)).unwrap();
        assert_eq!(
            hit_map.hit_test(close1.col, close1.row),
            Some(ChromeHitTarget::CloseWorkspace(1))
        );

        let mut drag = ChromeDragState::default();
        assert_eq!(
            drag.on_mouse_down(MouseButton::Left, ws1.col, ws1.row, &hit_map),
            ChromeMouseOutcome::None
        );
        assert!(!drag.is_dragging());
        assert_eq!(
            drag.on_mouse_up(MouseButton::Left, ws1.col, ws1.row, &hit_map),
            ChromeMouseOutcome::Click(ChromeHitTarget::WorkspaceTab(1))
        );

        // 1-cell jitter stays below threshold (`>= 2`).
        drag.on_mouse_down(MouseButton::Left, ws1.col, ws1.row, &hit_map);
        assert_eq!(
            drag.on_mouse_drag(MouseButton::Left, ws1.col + 1, ws1.row, &hit_map),
            ChromeMouseOutcome::None
        );
        assert!(!drag.is_dragging());
        assert_eq!(
            drag.on_mouse_up(MouseButton::Left, ws1.col + 1, ws1.row, &hit_map),
            ChromeMouseOutcome::Click(ChromeHitTarget::WorkspaceTab(1))
        );

        // Vertical drag (`|dy| > |dx|`) must not initiate horizontal reorder.
        drag.on_mouse_down(MouseButton::Left, ws1.col, ws1.row, &hit_map);
        assert_eq!(
            drag.on_mouse_drag(MouseButton::Left, ws1.col + 2, ws1.row + 3, &hit_map),
            ChromeMouseOutcome::None
        );
        assert!(!drag.is_dragging());
        drag.cancel();

        // Held left button moving >= 2 cols horizontally starts drag and drops cleanly.
        drag.on_mouse_down(MouseButton::Left, ws1.col, ws1.row, &hit_map);
        assert_eq!(
            drag.on_mouse_drag(MouseButton::Left, ws1.col + 2, ws1.row, &hit_map),
            ChromeMouseOutcome::DragStart {
                source: ChromeHitTarget::WorkspaceTab(1),
                col: ws1.col + 2,
                row: ws1.row
            }
        );
        assert!(drag.is_dragging());
        assert!(matches!(
            drag.on_mouse_up(MouseButton::Left, ws1.col + 4, ws1.row, &hit_map),
            ChromeMouseOutcome::DragDrop {
                source: ChromeHitTarget::WorkspaceTab(1),
                ..
            }
        ));
        assert!(!drag.is_dragging());
        assert_eq!(
            drag.on_mouse_drag(MouseButton::Left, ws1.col + 5, ws1.row, &hit_map),
            ChromeMouseOutcome::None
        );
    }
}
