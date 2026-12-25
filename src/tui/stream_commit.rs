//! Fence-safe incremental Markdown scrollback collector & compact solo cards (`ZPT-011`).
//!
//! Commits finished Markdown lines once via [`crate::render::render_markdown_with_theme`]
//! while exposing the uncommitted tail for the bottom live viewport, plus compact
//! `K3+K2`-only scrollback cards for user prompts, tool calls, subagents, and trajectory.

#![forbid(unsafe_code)]

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::render::{
    MAX_MARKDOWN_BYTES, RenderStyleSheet, render_markdown_with_theme, render_plain_prefixed,
};
use crate::tui::cells::truncate_end;
use crate::tui::theme::{Attention, AttentionGlyphSet, TuiTheme, badge_glyph};
use crate::tui::transcript::{MAX_TOOL_OUTPUT_PREVIEW_LINES, ToolCard, ToolCardStatus};

/// Default collapsed preview line cap for inline tool cards (`Ctrl-O` expands).
pub const COMPACT_TOOL_PREVIEW_LINES: usize = 10;

/// Newline- and code-fence-gated Markdown collector for incremental scrollback commits.
#[derive(Debug, Default, Clone)]
pub struct MarkdownStreamCollector {
    pending: String,
    committed_any: bool,
}

impl MarkdownStreamCollector {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
    pub fn pending_text(&self) -> &str {
        &self.pending
    }
    pub fn clear(&mut self) {
        self.pending.clear();
        self.committed_any = false;
    }
    pub fn in_open_fence(&self) -> bool {
        scan_pending_state(&self.pending).in_fence
    }

    pub fn push(&mut self, delta: &str) {
        let room = MAX_MARKDOWN_BYTES.saturating_sub(self.pending.len());
        if delta.is_empty() || room == 0 {
            return;
        }
        let mut take = delta.len().min(room);
        while take > 0 && !delta.is_char_boundary(take) {
            take -= 1;
        }
        self.pending.push_str(&delta[..take]);
    }

    pub fn commit_complete(&mut self, width: usize, sheet: RenderStyleSheet) -> Vec<Line<'static>> {
        let state = scan_pending_state(&self.pending);
        if state.safe_commit_end == 0 {
            return Vec::new();
        }
        let chunk: String = self.pending.drain(..state.safe_commit_end).collect();
        self.render_chunk(&chunk, width, sheet)
    }

    pub fn push_delta(
        &mut self,
        delta: &str,
        width: usize,
        sheet: RenderStyleSheet,
    ) -> Vec<Line<'static>> {
        self.push(delta);
        self.commit_complete(width, sheet)
    }

    pub fn uncommitted_lines(&self, width: usize, sheet: RenderStyleSheet) -> Vec<Line<'static>> {
        if self.pending.is_empty() {
            Vec::new()
        } else {
            render_markdown_with_theme(&self.pending, width, sheet)
        }
    }

    pub fn finish(&mut self, width: usize, sheet: RenderStyleSheet) -> Vec<Line<'static>> {
        if self.pending.is_empty() {
            self.committed_any = false;
            return Vec::new();
        }
        let tail = std::mem::take(&mut self.pending);
        let lines = self.render_chunk(&tail, width, sheet);
        self.committed_any = false;
        lines
    }

    fn render_chunk(
        &mut self,
        chunk: &str,
        width: usize,
        sheet: RenderStyleSheet,
    ) -> Vec<Line<'static>> {
        if chunk.trim().is_empty() {
            return if self.committed_any {
                vec![Line::default()]
            } else {
                Vec::new()
            };
        }
        let mut lines = Vec::new();
        if self.committed_any && chunk.starts_with('\n') {
            lines.push(Line::default());
        }
        lines.extend(render_markdown_with_theme(chunk, width, sheet));
        self.committed_any = true;
        lines
    }
}

struct PendingScan {
    safe_commit_end: usize,
    in_fence: bool,
}

fn scan_pending_state(text: &str) -> PendingScan {
    let (mut fence, mut in_table, mut safe_commit_end, mut offset) = (None, false, 0usize, 0usize);
    for raw in text.split_inclusive('\n') {
        let Some(without_nl) = raw.strip_suffix('\n') else {
            break;
        };
        let line = without_nl.strip_suffix('\r').unwrap_or(without_nl);
        let next = offset + raw.len();
        if let Some((marker, len)) = fence {
            if let Some((cm, clen, has_lang)) = parse_fence_line(line)
                && cm == marker
                && clen >= len
                && !has_lang
            {
                fence = None;
                safe_commit_end = next;
            }
        } else if let Some((marker, len, _)) = parse_fence_line(line) {
            if in_table {
                safe_commit_end = offset;
                in_table = false;
            }
            fence = Some((marker, len));
        } else if line.contains('|') && !line.trim().is_empty() {
            in_table = true;
        } else {
            in_table = false;
            safe_commit_end = next;
        }
        offset = next;
    }
    PendingScan {
        safe_commit_end,
        in_fence: fence.is_some(),
    }
}

fn parse_fence_line(line: &str) -> Option<(char, usize, bool)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == marker).count();
    (count >= 3).then(|| (marker, count, !trimmed[count..].trim().is_empty()))
}

/// Compact inline user prompt card (`› <prompt>`).
pub fn render_user_card(
    text: &str,
    width: usize,
    theme: &TuiTheme,
    unicode: bool,
) -> Vec<Line<'static>> {
    let prefix = if unicode { "› " } else { "> " };
    let p_style = Style::default()
        .fg(theme.focus_accent_color())
        .add_modifier(Modifier::BOLD);
    let body_style = Style::default().fg(theme.adaptive().text_fg);
    render_plain_prefixed(prefix, text, width.max(1), p_style)
        .into_iter()
        .map(|line| {
            Line::from(
                line.spans
                    .into_iter()
                    .enumerate()
                    .map(|(i, s)| {
                        if i == 0 {
                            s
                        } else {
                            Span::styled(s.content, body_style)
                        }
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

/// Compact 1-line tool card with bounded preview (`<= 10` collapsed, `<= 48` expanded).
pub fn render_tool_card(
    card: &ToolCard,
    expanded: bool,
    width: usize,
    theme: &TuiTheme,
    unicode: bool,
) -> Vec<Line<'static>> {
    let width = width.max(1);
    let glyph = card.status.glyph(unicode);
    let g_style = match card.status {
        ToolCardStatus::Running => theme.warn_style(),
        ToolCardStatus::Success => theme.ok_style(),
        ToolCardStatus::Failed | ToolCardStatus::Denied => theme.error_style(),
    };
    let name_style = Style::default()
        .fg(theme.adaptive().text_fg)
        .add_modifier(Modifier::BOLD);
    let mut header = vec![
        Span::styled(format!("{glyph} "), g_style),
        Span::styled(card.tool_name.clone(), name_style),
    ];
    let used = UnicodeWidthStr::width(glyph) + 1 + UnicodeWidthStr::width(card.tool_name.as_str());
    if !card.target.is_empty() && width > used + 1 {
        let t = truncate_end(&card.target, width.saturating_sub(used + 1));
        header.push(Span::styled(format!(" {t}"), theme.dim_style()));
    }
    let mut lines = vec![Line::from(header)];
    if card.output.trim().is_empty() {
        return lines;
    }
    let limit = if expanded {
        MAX_TOOL_OUTPUT_PREVIEW_LINES
    } else {
        COMPACT_TOOL_PREVIEW_LINES
    };
    let raw_lines: Vec<&str> = card.output.lines().collect();
    let bar = if unicode { "  ▎ " } else { "  | " };
    let body_w = width.saturating_sub(UnicodeWidthStr::width(bar)).max(1);
    let bar_style = Style::default().fg(theme.surface_dim_color());
    for raw in raw_lines.iter().take(limit) {
        lines.push(Line::from(vec![
            Span::styled(bar, bar_style),
            Span::styled(truncate_end(raw, body_w), theme.dim_style()),
        ]));
    }
    if raw_lines.len() > limit {
        let hidden = raw_lines.len() - limit;
        let note = if unicode {
            format!("  … +{hidden} lines (Ctrl-O)")
        } else {
            format!("  ... +{hidden} lines (Ctrl-O)")
        };
        lines.push(Line::from(Span::styled(
            truncate_end(&note, width),
            theme.dim_style(),
        )));
    }
    lines
}

/// Compact 1-line subagent lifecycle entry for parent scrollback.
pub fn render_subagent_card(
    label: &str,
    attention: Attention,
    detail: &str,
    width: usize,
    theme: &TuiTheme,
    unicode: bool,
) -> Vec<Line<'static>> {
    let width = width.max(1);
    let glyph = if unicode {
        badge_glyph(attention, AttentionGlyphSet::Dots)
    } else {
        match attention {
            Attention::Blocked => "!",
            Attention::DoneUnseen => "+",
            Attention::Working => "~",
            Attention::IdleSeen => "o",
            Attention::Unknown => ".",
        }
    };
    let mut spans = vec![
        Span::styled(format!("{glyph} "), theme.attention_style(attention)),
        Span::styled(
            label.to_owned(),
            Style::default()
                .fg(theme.adaptive().text_fg)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let sep = if unicode { " · " } else { " - " };
    let used = UnicodeWidthStr::width(glyph) + 1 + UnicodeWidthStr::width(label);
    let sep_w = UnicodeWidthStr::width(sep);
    if !detail.is_empty() && width > used + sep_w {
        let rest = truncate_end(detail, width.saturating_sub(used + sep_w));
        spans.push(Span::styled(format!("{sep}{rest}"), theme.dim_style()));
    }
    vec![Line::from(spans)]
}

/// Compact scrollback card for `/trajectory` or `/cost` summaries.
pub fn render_trajectory_card(
    title: &str,
    stats_summary: &str,
    entries: &[&str],
    width: usize,
    theme: &TuiTheme,
    unicode: bool,
) -> Vec<Line<'static>> {
    let width = width.max(1);
    let (bar, sep, bullet) = if unicode {
        ("▎ ", " · ", "  • ")
    } else {
        ("| ", " - ", "  - ")
    };
    let accent = Style::default().fg(theme.focus_accent_color());
    let mut header = vec![
        Span::styled(bar, accent),
        Span::styled(
            title.to_owned(),
            Style::default()
                .fg(theme.adaptive().text_fg)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let used = UnicodeWidthStr::width(bar) + UnicodeWidthStr::width(title);
    let sep_w = UnicodeWidthStr::width(sep);
    if !stats_summary.is_empty() && width > used + sep_w {
        let rest = truncate_end(stats_summary, width.saturating_sub(used + sep_w));
        header.push(Span::styled(format!("{sep}{rest}"), theme.dim_style()));
    }
    let mut lines = vec![Line::from(header)];
    let body_w = width.saturating_sub(UnicodeWidthStr::width(bullet)).max(1);
    let body_style = Style::default().fg(theme.adaptive().text_fg);
    for entry in entries {
        lines.push(Line::from(vec![
            Span::styled(bullet, accent),
            Span::styled(truncate_end(entry, body_w), body_style),
        ]));
    }
    lines
}
