//! Compact zero-workbench inline `/btw <question>` card for `zenpi --solo` (`ZPT-014`).
//!
//! Strictly isolated from workbench modules (`shell`, `bento`, `chrome`, `workspace`,
//! `project_workspace`, `worktree`, `ssh`), zero alt-screen/mouse tokens, zero
//! legacy ANSI `Color::*` literals, and `#![forbid(unsafe_code)]`.
#![forbid(unsafe_code)]

use std::sync::Arc;

use ratatui::{buffer::Buffer, layout::Rect, style::*, widgets::*};

use crate::slab::{BranchManifestV1, ExtentDescriptorV1, LineageSnapshot, SpineEntryV1};
use crate::synergy::btw_contract::{BtwEvent, BtwReceipt, BtwStatus};
use crate::tui::{
    cells::truncate_end,
    theme::{BadgeKind, TuiTheme},
};

/// Parsed inline `/btw` or `/copy btw` command in `zenpi --solo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoloBtwCommand {
    Ask(String),
    Cancel,
    Copy,
}

/// Parse `/btw <question>`, `/btw cancel`, or `/copy btw` in `--solo`.
pub fn parse_solo_btw_command(input: &str) -> Option<Result<SoloBtwCommand, String>> {
    let trimmed = input.trim();
    if let Some(rest) = trimmed
        .strip_prefix("/btw")
        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
    {
        let q = rest.trim();
        if q.is_empty() {
            return Some(Err("usage: /btw <question> | /btw cancel".into()));
        }
        if q.eq_ignore_ascii_case("cancel") {
            return Some(Ok(SoloBtwCommand::Cancel));
        }
        return Some(Ok(SoloBtwCommand::Ask(q.to_owned())));
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() == 2
        && parts[0].eq_ignore_ascii_case("/copy")
        && parts[1].eq_ignore_ascii_case("btw")
    {
        return Some(Ok(SoloBtwCommand::Copy));
    }
    None
}

/// Compact inline side-question card rendered above the `--solo` composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoloBtwCard {
    pub request_id: String,
    pub question: String,
    pub status: BtwStatus,
    pub answer: String,
    pub error: Option<String>,
    pub shared_prefix_extents: usize,
}

impl SoloBtwCard {
    pub fn new(
        request_id: impl Into<String>,
        question: impl Into<String>,
        shared_prefix_extents: usize,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            question: question.into(),
            status: BtwStatus::Streaming,
            answer: String::new(),
            error: None,
            shared_prefix_extents,
        }
    }

    pub const fn is_in_flight(&self) -> bool {
        matches!(self.status, BtwStatus::Queued | BtwStatus::Streaming)
    }

    pub fn desired_height(&self, _width: u16) -> u16 {
        let body_lines = if !self.answer.is_empty() {
            self.answer.lines().count().clamp(1, 3) as u16
        } else {
            1
        };
        // 1 header + 1 question + body_lines (max 5 rows, compact & calm).
        (2 + body_lines).min(5)
    }

    pub fn apply_event(&mut self, event: &BtwEvent) {
        match event {
            BtwEvent::Started { .. } => self.status = BtwStatus::Streaming,
            BtwEvent::TextDelta { delta, .. } => {
                self.status = BtwStatus::Streaming;
                self.answer.push_str(delta);
            }
            BtwEvent::Completed { answer, .. } => {
                self.status = BtwStatus::Completed;
                if !answer.is_empty() {
                    self.answer.clone_from(answer);
                }
            }
            BtwEvent::Cancelled { .. } => {
                self.status = BtwStatus::Cancelled;
            }
            BtwEvent::Failed { error, .. } => {
                self.status = BtwStatus::Failed;
                self.error = Some(error.clone());
            }
            BtwEvent::ReasoningDelta { .. } => {}
        }
    }

    pub fn apply_receipt(&mut self, receipt: &BtwReceipt) {
        self.status = receipt.status;
        if !receipt.answer.is_empty() {
            self.answer.clone_from(&receipt.answer);
        }
        self.error.clone_from(&receipt.error);
    }

    /// Render the inline side-question card with theme tokens ONLY (zero legacy ANSI colors).
    pub fn render(&self, area: Rect, theme: &TuiTheme, unicode: bool, buf: &mut Buffer) {
        if area.width < 8 || area.height < 2 {
            return;
        }
        let bg = theme.elevated_style();
        Clear.render(area, buf);
        buf.set_style(area, bg);

        let w = usize::from(area.width);
        let sep = if unicode { " · " } else { " - " };
        let (state_lbl, badge_st, hint) = match self.status {
            BtwStatus::Queued | BtwStatus::Streaming => (
                "streaming",
                theme.badge_style(BadgeKind::Info),
                "Esc cancel",
            ),
            BtwStatus::Completed => (
                "done",
                theme.badge_style(BadgeKind::Ok),
                "Esc dismiss · /copy btw",
            ),
            BtwStatus::Cancelled => (
                "cancelled",
                theme.badge_style(BadgeKind::Warn),
                "Esc dismiss",
            ),
            BtwStatus::Failed => ("failed", theme.badge_style(BadgeKind::Error), "Esc dismiss"),
        };
        let hdr = format!(" btw{sep}{state_lbl}{sep}{hint} ");
        buf.set_stringn(area.x, area.y, truncate_end(&hdr, w), w, badge_st);

        let q_line = format!(" Q: {}", self.question.trim());
        let q_st = Style::new().fg(theme.focus_accent_color()).bold();
        buf.set_stringn(area.x, area.y + 1, truncate_end(&q_line, w), w, q_st);

        let body_rows = usize::from(area.height.saturating_sub(2));
        if body_rows == 0 {
            return;
        }
        let (lines, body_st): (Vec<String>, Style) = if !self.answer.is_empty() {
            (
                self.answer
                    .lines()
                    .take(body_rows)
                    .map(|l| format!(" {l}"))
                    .collect(),
                bg,
            )
        } else if let Some(err) = &self.error {
            (vec![format!(" error: {err}")], theme.error_style())
        } else if matches!(self.status, BtwStatus::Cancelled) {
            (vec![" cancelled".into()], theme.dim_style())
        } else {
            (vec![" thinking…".into()], theme.dim_style())
        };
        for (idx, line) in lines.into_iter().take(body_rows).enumerate() {
            buf.set_stringn(
                area.x,
                area.y + 2 + idx as u16,
                truncate_end(&line, w),
                w,
                body_st,
            );
        }
    }
}

/// Fallback empty `LineageSnapshot` for non-slab legacy JSONL sessions.
pub fn empty_solo_lineage_snapshot() -> (Arc<LineageSnapshot>, Arc<[SpineEntryV1]>) {
    let manifest =
        BranchManifestV1::new(&[ExtentDescriptorV1::default()]).expect("default branch manifest");
    (
        Arc::new(LineageSnapshot {
            manifest,
            extents: Vec::new(),
        }),
        Arc::from(Vec::<SpineEntryV1>::new()),
    )
}
