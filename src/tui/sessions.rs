//! Live Session Picker, Tree & Recovery Inspector pane (`ZPT-007`).
//!
//! Renders [`crate::session::SessionSummary`] rows with active selection,
//! turn/event counts, branch/replay metadata, recovery warning counters, slim
//! scrollbar, and typed [`SessionUiAction`] mutations.

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use crate::session::SessionSummary;
use crate::tui::cells::{
    ScrollbarMetrics, render_slim_scrollbar, scrollbar_gutter_width, truncate_end,
};
use crate::tui::theme::{BadgeKind, TuiTheme};

/// Optional tree / replay presentation metadata attached to a [`SessionSummary`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionRowMeta {
    pub branch_label: Option<String>,
    pub depth: u8,
    pub is_current: bool,
    pub replay_sequence: Option<u64>,
}

/// One session picker row combining durable [`SessionSummary`] and tree metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub summary: SessionSummary,
    pub meta: SessionRowMeta,
}

impl SessionRow {
    pub fn from_summary(summary: SessionSummary) -> Self {
        Self {
            summary,
            meta: SessionRowMeta::default(),
        }
    }

    pub fn display_name(&self) -> &str {
        self.summary
            .name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&self.summary.session_id)
    }
}

/// Typed action emitted by [`SessionsPaneState::handle_key`] / `handle_mouse`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionUiAction {
    None,
    Resume(String),
    NewSession,
    Fork(String),
    Refresh,
}

/// Hit targets recorded during render for mouse selection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionsHitMap {
    pub list_area: Rect,
    pub row_ids: Vec<(u16, String)>,
}

/// Live Session Picker & Recovery Inspector state.
#[derive(Clone, Debug)]
pub struct SessionsPaneState {
    rows: Vec<SessionRow>,
    selected: usize,
    scroll: usize,
    unicode: bool,
    hits: SessionsHitMap,
}

impl Default for SessionsPaneState {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            selected: 0,
            scroll: 0,
            unicode: true,
            hits: SessionsHitMap::default(),
        }
    }
}

impl SessionsPaneState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn rows(&self) -> &[SessionRow] {
        &self.rows
    }

    pub fn selected_row(&self) -> Option<&SessionRow> {
        self.rows.get(self.selected)
    }

    pub const fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn set_unicode(&mut self, unicode: bool) {
        self.unicode = unicode;
    }

    pub fn set_summaries(&mut self, summaries: Vec<SessionSummary>) {
        self.set_rows(
            summaries
                .into_iter()
                .map(SessionRow::from_summary)
                .collect(),
        );
    }

    pub fn set_rows(&mut self, rows: Vec<SessionRow>) {
        self.rows = rows;
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.scroll = self.scroll.min(self.selected);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SessionUiAction {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                SessionUiAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.rows.is_empty() {
                    self.selected = (self.selected + 1).min(self.rows.len() - 1);
                }
                SessionUiAction::None
            }
            KeyCode::Enter => self
                .selected_row()
                .map(|r| SessionUiAction::Resume(r.summary.session_id.clone()))
                .unwrap_or(SessionUiAction::None),
            KeyCode::Char('n') => SessionUiAction::NewSession,
            KeyCode::Char('f') => self
                .selected_row()
                .map(|r| SessionUiAction::Fork(r.summary.session_id.clone()))
                .unwrap_or(SessionUiAction::None),
            KeyCode::Char('r') => SessionUiAction::Refresh,
            _ => SessionUiAction::None,
        }
    }

    pub fn handle_mouse(&mut self, ev: MouseEvent) -> SessionUiAction {
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left)
                if rect_contains(self.hits.list_area, ev.column, ev.row) =>
            {
                if let Some((_, id)) = self.hits.row_ids.iter().find(|(y, _)| *y == ev.row)
                    && let Some(idx) = self.rows.iter().position(|r| &r.summary.session_id == id)
                {
                    let already = self.selected == idx;
                    self.selected = idx;
                    if already {
                        return SessionUiAction::Resume(id.clone());
                    }
                }
                SessionUiAction::None
            }
            MouseEventKind::ScrollUp if rect_contains(self.hits.list_area, ev.column, ev.row) => {
                self.selected = self.selected.saturating_sub(1);
                SessionUiAction::None
            }
            MouseEventKind::ScrollDown if rect_contains(self.hits.list_area, ev.column, ev.row) => {
                if !self.rows.is_empty() {
                    self.selected = (self.selected + 1).min(self.rows.len() - 1);
                }
                SessionUiAction::None
            }
            _ => SessionUiAction::None,
        }
    }

    /// Render the session list, tree prefixes, recovery badges, and inspector footer.
    pub fn render(&mut self, area: Rect, theme: &TuiTheme, focused: bool, buf: &mut Buffer) {
        self.hits = SessionsHitMap::default();
        let clipped = area.intersection(*buf.area());
        if clipped.width == 0 || clipped.height == 0 {
            return;
        }
        let canvas = theme.canvas_style();
        for y in clipped.y..clipped.bottom() {
            for x in clipped.x..clipped.right() {
                buf[(x, y)].set_symbol(" ").set_style(canvas);
            }
        }
        if self.rows.is_empty() {
            let msg = truncate_end(
                "No sessions found (n: new)",
                usize::from(clipped.width.saturating_sub(1)),
            );
            buf.set_stringn(
                clipped.x + 1,
                clipped.y,
                msg,
                usize::from(clipped.width),
                theme.dim_style(),
            );
            return;
        }

        let show_footer = clipped.height >= 4;
        let list_h = clipped
            .height
            .saturating_sub(if show_footer { 2 } else { 0 });
        let list_area = Rect::new(clipped.x, clipped.y, clipped.width, list_h);
        self.hits.list_area = list_area;

        let vis = usize::from(list_area.height);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected + 1 - vis;
        }
        let max_off = self.rows.len().saturating_sub(vis);
        let gutter = scrollbar_gutter_width(true, false, list_area.width);
        let row_w = list_area.width.saturating_sub(gutter).max(1);

        for (i, row) in self.rows.iter().skip(self.scroll).take(vis).enumerate() {
            let abs = self.scroll + i;
            let y = list_area.y + i as u16;
            let active = abs == self.selected;
            let row_style = if active {
                theme.active_row_style()
            } else {
                canvas
            };
            for x in list_area.x..list_area.x + row_w {
                buf[(x, y)].set_symbol(" ").set_style(row_style);
            }

            let indent = if row.meta.depth > 0 {
                let pad = "  ".repeat(usize::from(row.meta.depth.saturating_sub(1).min(3)));
                let branch_g = if self.unicode { "└─ " } else { "\\- " };
                format!(" {pad}{branch_g}")
            } else if row.meta.is_current {
                if self.unicode { " ● " } else { " * " }.to_owned()
            } else {
                "   ".to_owned()
            };

            let counts = format!(
                "{}t · {}ev",
                row.summary.turn_count, row.summary.event_count
            );
            let mut right_meta = counts;
            if let Some(seq) = row.meta.replay_sequence {
                right_meta.push_str(&format!(" · #{seq}"));
            }
            if row.summary.recovery_warnings > 0 {
                right_meta.push_str(&format!(" !{}", row.summary.recovery_warnings));
            }
            let right_w = UnicodeWidthStr::width(right_meta.as_str()) as u16;

            let lead_style = if row.meta.is_current && !active {
                theme.ok_style()
            } else {
                row_style
            };
            let x1 = buf
                .set_stringn(list_area.x, y, &indent, usize::from(row_w), lead_style)
                .0;
            let name_budget = usize::from(
                (list_area.x + row_w)
                    .saturating_sub(x1)
                    .saturating_sub(if row_w > right_w + 10 { right_w + 2 } else { 0 }),
            );
            let mut label = row.display_name().to_owned();
            if let Some(br) = row.meta.branch_label.as_deref() {
                let icon = if self.unicode { "⎇ " } else { "br:" };
                label.push_str(&format!(" {icon}{br}"));
            }
            buf.set_stringn(
                x1,
                y,
                truncate_end(&label, name_budget),
                name_budget,
                row_style.add_modifier(if active {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            );

            if row_w > right_w + 10 {
                let rx = list_area.x + row_w - right_w - 1;
                let rst = if active {
                    row_style
                } else if row.summary.recovery_warnings > 0 {
                    theme.badge_style(BadgeKind::Warn)
                } else {
                    theme.dim_style()
                };
                buf.set_stringn(rx, y, &right_meta, usize::from(right_w), rst);
            }
            self.hits.row_ids.push((y, row.summary.session_id.clone()));
        }

        if gutter > 0 {
            let offset_from_bottom = max_off.saturating_sub(self.scroll);
            let metrics = ScrollbarMetrics::compute(
                vis,
                self.rows.len(),
                offset_from_bottom,
                list_area.height,
            );
            let track = Rect::new(list_area.right() - 1, list_area.y, 1, list_area.height);
            render_slim_scrollbar(track, metrics.as_ref(), focused, theme, buf);
        }

        if show_footer && let Some(sel) = self.selected_row() {
            let div_y = list_area.bottom();
            let hbar = if self.unicode { "─" } else { "-" };
            let hair = Style::default().fg(theme.surface_dim_color());
            for x in clipped.x..clipped.right() {
                buf[(x, div_y)].set_symbol(hbar).set_style(hair);
            }
            let detail = format!(
                " {} · seq:{} · handoffs:{} · warnings:{} ",
                sel.summary.session_id,
                sel.summary.next_seq,
                sel.summary.handoff_count,
                sel.summary.recovery_warnings,
            );
            let fy = div_y + 1;
            if fy < clipped.bottom() {
                buf.set_stringn(
                    clipped.x,
                    fy,
                    truncate_end(&detail, usize::from(clipped.width)),
                    usize::from(clipped.width),
                    theme.dim_style(),
                );
            }
        }
    }
}

const fn rect_contains(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x
        && col < r.x.saturating_add(r.width)
        && row >= r.y
        && row < r.y.saturating_add(r.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synergy::tokens::{ColorDepth, ThemeMode};

    fn make_summary(id: &str, name: Option<&str>, turns: usize, warnings: usize) -> SessionSummary {
        SessionSummary {
            path: format!("/tmp/{id}.jsonl"),
            session_id: id.into(),
            name: name.map(str::to_owned),
            created_at_ms: 1_700_000_000_000,
            turn_count: turns,
            handoff_count: 1,
            handoff_record_count: 1,
            runtime_intent_count: 0,
            event_count: turns * 4,
            recovery_warnings: warnings,
            next_seq: (turns * 4 + 1) as u64,
        }
    }

    #[test]
    fn renders_summaries_branch_recovery_badges_and_emits_typed_actions() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let mut st = SessionsPaneState::new();
        st.set_rows(vec![
            SessionRow {
                summary: make_summary("sess-01", Some("main-work"), 5, 0),
                meta: SessionRowMeta {
                    branch_label: Some("feat/v4".into()),
                    depth: 0,
                    is_current: true,
                    replay_sequence: Some(21),
                },
            },
            SessionRow {
                summary: make_summary("sess-02", Some("fork-debug"), 2, 3),
                meta: SessionRowMeta {
                    branch_label: None,
                    depth: 1,
                    is_current: false,
                    replay_sequence: None,
                },
            },
        ]);

        let area = Rect::new(0, 0, 72, 8);
        let mut buf = Buffer::empty(area);
        st.render(area, &theme, true, &mut buf);
        let txt: String = (0..8)
            .map(|y| (0..72).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(txt.contains("main-work"));
        assert!(txt.contains("⎇ feat/v4"));
        assert!(txt.contains("5t · 20ev"));
        assert!(txt.contains("!3"));
        assert!(txt.contains("└─ fork-debug"));

        let k = |c| KeyEvent::new(c, crossterm::event::KeyModifiers::NONE);
        assert_eq!(
            st.handle_key(k(KeyCode::Enter)),
            SessionUiAction::Resume("sess-01".into())
        );
        assert_eq!(
            st.handle_key(k(KeyCode::Char('n'))),
            SessionUiAction::NewSession
        );
        assert_eq!(st.handle_key(k(KeyCode::Down)), SessionUiAction::None);
        assert_eq!(
            st.handle_key(k(KeyCode::Char('f'))),
            SessionUiAction::Fork("sess-02".into())
        );
        assert_eq!(
            st.handle_key(k(KeyCode::Char('r'))),
            SessionUiAction::Refresh
        );
    }
}
