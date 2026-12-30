//! Pure state, viewport layout, key routing, and rendering for `zenpi --solo` (`ZPT-012`).
#![forbid(unsafe_code)]

use std::{collections::VecDeque, path::Path, process::Command, time::*};

use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use ratatui::{buffer::Buffer, layout::Rect, style::*, text::*, widgets::*};

use crate::approval::ApprovalRequest;
use crate::render::RenderStyleSheet;
use crate::synergy::{agent_graph::*, subagent::*, tokens::*};
use crate::tui::{
    approvals::*, cells::*, composer::*, palette::*, probe::*, solo::btw::SoloBtwCard,
    stream_commit::*, theme::*,
};

pub const SOLO_APPROVAL_MIN_ROWS: u16 = 10;
const DOUBLE_ESC: Duration = Duration::from_millis(550);
const GLYPHS: [(&str, &str, &str, &str); 2] =
    [(" - ", " / ", "in:", "out:"), (" · ", " • ", "↑", "↓")];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ThreadFocus {
    #[default]
    Main,
    Worker(String),
}
impl ThreadFocus {
    pub fn label(&self) -> &str {
        if let Self::Worker(id) = self {
            id
        } else {
            "main"
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadChip {
    pub id: String,
    pub attention: Attention,
    pub pending_approval: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewindEntry {
    pub entry_id: String,
    pub label: String,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoloFooterData {
    pub cwd_display: String,
    pub git_branch: Option<String>,
    pub git_dirty: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
    pub context_percent: Option<u8>,
    pub model: String,
    pub reasoning_effort: Option<String>,
}
impl SoloFooterData {
    pub fn format_line(&self, u: bool) -> String {
        let (sep, bul, up, dn) = GLYPHS[usize::from(u)];
        let st = ["", "*"][usize::from(self.git_dirty)];
        let br = self
            .git_branch
            .as_deref()
            .map_or(String::new(), |b| format!(" ({b}{st})"));
        let ca = if self.cache_read_tokens > 0 {
            format!(" R{}", tok(self.cache_read_tokens))
        } else {
            "".into()
        };
        let co = if self.cost_usd > 0.0 {
            format!(" ${:.3}", self.cost_usd)
        } else {
            "".into()
        };
        let cx = self
            .context_percent
            .map_or(String::new(), |p| format!(" {p}%"));
        let md = if self.model.is_empty() {
            "default"
        } else {
            &self.model
        };
        let ef = self
            .reasoning_effort
            .as_deref()
            .filter(|e| !e.is_empty())
            .map_or(String::new(), |e| format!("{bul}{e}"));
        let (i, o, cwd) = (
            tok(self.input_tokens),
            tok(self.output_tokens),
            &self.cwd_display,
        );
        format!("{cwd}{br}{sep}{up}{i} {dn}{o}{ca}{co}{cx}{sep}{md}{ef}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoloKeyAction {
    None,
    Redraw,
    SubmitMain(ComposerSubmission),
    SteerMain(String),
    QueueFollowUp(String),
    SendWorker(String, String),
    CancelActive,
    CancelBtw,
    DismissBtw,
    ApprovalAction(Option<String>, ApprovalUiAction),
    FocusChanged(ThreadFocus),
    OpenRewindPicker,
    RewindSelect(String),
    OpenExternalEditor,
    CycleReasoning,
    Quit,
}

pub struct SoloShellState {
    pub theme: TuiTheme,
    pub unicode: bool,
    pub composer: ComposerState,
    pub palette: PaletteState,
    pub approvals: ApprovalInspectorState,
    pub stream: MarkdownStreamCollector,
    pub focus: ThreadFocus,
    pub threads: Vec<ThreadChip>,
    pub unread_mail: usize,
    pub footer: SoloFooterData,
    pub queued_followups: VecDeque<String>,
    pub rewind_entries: Option<(Vec<RewindEntry>, usize)>,
    pub btw_card: Option<SoloBtwCard>,
    pub last_btw_answer: Option<String>,
    pub last_copied_btw: Option<String>,
    pub notice: Option<String>,
    pub expand_tools: bool,
    pub busy: Option<(Instant, String)>,
    last_esc: Option<Instant>,
}

impl SoloShellState {
    pub fn new(cwd: impl Into<String>, model: impl Into<String>, unicode: bool) -> Self {
        let hp = HostTerminalPalette::default();
        let main = ThreadChip {
            id: "main".into(),
            attention: Attention::IdleSeen,
            pending_approval: false,
        };
        let mut s = Self {
            theme: TuiTheme::from_env(ThemeMode::Dark).adapt_to_host(&hp, true),
            unicode,
            composer: ComposerState::new("solo"),
            palette: PaletteState::new(),
            approvals: ApprovalInspectorState::new(),
            stream: MarkdownStreamCollector::new(),
            focus: ThreadFocus::Main,
            threads: vec![main],
            unread_mail: 0,
            footer: SoloFooterData {
                cwd_display: cwd.into(),
                model: model.into(),
                ..Default::default()
            },
            queued_followups: VecDeque::new(),
            rewind_entries: None,
            btw_card: None,
            last_btw_answer: None,
            last_copied_btw: None,
            notice: None,
            expand_tools: false,
            busy: None,
            last_esc: None,
        };
        s.composer.set_unicode(unicode);
        s.palette.set_unicode(unicode);
        s.approvals.set_unicode(unicode);
        s
    }
    pub fn sheet(&self) -> RenderStyleSheet {
        self.theme.render_style_sheet(self.unicode)
    }
    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }
    pub fn show_agent_strip(&self) -> bool {
        self.threads.len() > 1 || self.unread_mail > 0
    }
    pub fn active_approval_owner(&self) -> Option<String> {
        let l = self.approvals.current()?.project_label.as_deref()?;
        (l != "main").then(|| l.to_owned())
    }
    pub fn set_busy(&mut self, on: bool, label: impl Into<String>) {
        let t = self.busy.as_ref().map_or_else(Instant::now, |(s, _)| *s);
        self.busy = on.then(|| (t, label.into()));
        self.refresh_busy_badge();
    }
    pub fn refresh_busy_badge(&mut self) {
        let b = match (self.approvals.current().is_some(), &self.busy) {
            (true, _) => Some(BusyState::waiting_approval().with_hint("y/n · esc")),
            (false, Some((s, l))) => {
                let mut x = BusyState::thinking(s.elapsed().as_secs()).with_hint("esc");
                x.label.clone_from(l);
                Some(x)
            }
            (false, None) => None,
        };
        self.composer.set_busy(b);
    }
    pub fn push_approval(&mut self, req: &ApprovalRequest, worker: Option<String>) {
        let lbl = Some(worker.unwrap_or_else(|| "main".into()));
        self.approvals
            .push_item(ApprovalItem::from_request(req, lbl));
        self.refresh_busy_badge();
    }
    pub fn remove_approval(&mut self, request_id: &str) {
        self.approvals.remove_request(request_id);
        self.refresh_busy_badge();
    }
    pub fn sync_workers(&mut self, workers: &[SubagentThreadSnapshot]) {
        let blk = self.approvals.current().is_some() && self.active_approval_owner().is_none();
        let att = [Attention::IdleSeen, Attention::Working, Attention::Blocked]
            [if blk { 2 } else { usize::from(self.is_busy()) }];
        let mut chips = vec![ThreadChip {
            id: "main".into(),
            attention: att,
            pending_approval: blk,
        }];
        for s in workers {
            let st = s.preview.status;
            let pend = s.pending_request.is_some() || st == AgentStatus::WaitingApproval;
            let att = Attention::from_agent_status(st, s.unread_events == 0);
            chips.push(ThreadChip {
                id: s.preview.agent_id.clone(),
                attention: att,
                pending_approval: pend,
            });
        }
        if !chips.iter().any(|c| c.id == self.focus.label()) {
            self.focus = ThreadFocus::Main;
        }
        self.threads = chips;
    }
    pub fn cycle_focus(&mut self, step: isize) -> ThreadFocus {
        let n = self.threads.len() as isize;
        let lbl = self.focus.label();
        let cur = self.threads.iter().position(|t| t.id == lbl).unwrap_or(0) as isize;
        let i = if n <= 1 {
            0
        } else {
            (cur + step).rem_euclid(n) as usize
        };
        let id = self.threads[i].id.clone();
        self.focus_thread(&id);
        self.focus.clone()
    }
    pub fn focus_thread(&mut self, target: &str) -> bool {
        let Some(i) = self.threads.iter().position(|c| c.id == target) else {
            return false;
        };
        self.focus = match i {
            0 => ThreadFocus::Main,
            _ => ThreadFocus::Worker(target.into()),
        };
        true
    }
    pub fn open_rewind_picker(&mut self, entries: Vec<RewindEntry>) {
        if entries.is_empty() {
            self.notice = Some("No prior turns available to rewind".into());
            return;
        }
        let sel = entries
            .iter()
            .rposition(|e| e.active)
            .unwrap_or(entries.len() - 1);
        self.rewind_entries = Some((entries, sel));
    }
    pub fn desired_viewport_height(&self, width: u16, max_rows: u16) -> u16 {
        let w = width.max(8);
        let base = self.composer.desired_height(w) + 1 + u16::from(self.show_agent_strip());
        let qn = u16::from(!self.queued_followups.is_empty()) + u16::from(self.notice.is_some());
        let mut h = base + qn;
        if !self.stream.is_empty() {
            let n = self
                .stream
                .uncommitted_lines(usize::from(w), self.sheet())
                .len();
            h += (n as u16).min(6);
        }
        h += u16::from(self.approvals.current().is_some()) * SOLO_APPROVAL_MIN_ROWS;
        let pn = self.palette.items().len() as u16;
        if self.palette.is_open() && pn > 0 {
            h += pn.min(MAX_PALETTE_VISIBLE_ROWS) + 2;
        }
        let rw = self
            .rewind_entries
            .as_ref()
            .map_or(0, |(e, _)| (e.len() as u16).min(7) + 2);
        let btw_h = self.btw_card.as_ref().map_or(0, |c| c.desired_height(w));
        (h + rw + btw_h).clamp(base, max_rows.max(4))
    }
    pub fn handle_key(&mut self, key: KeyEvent) -> SoloKeyAction {
        use SoloKeyAction as A;
        if key.code != K::Null {
            self.notice = None;
        }
        if let Some((e, sel)) = self.rewind_entries.as_mut() {
            let max = e.len().saturating_sub(1);
            match key.code {
                K::Esc => self.rewind_entries = None,
                K::Up | K::Char('k') => *sel = sel.saturating_sub(1),
                K::Down | K::Char('j') => *sel = (*sel + 1).min(max),
                K::Enter => {
                    let id = e.get(*sel).map(|x| x.entry_id.clone());
                    self.rewind_entries = None;
                    return id.map_or(A::Redraw, A::RewindSelect);
                }
                _ => return A::None,
            }
            return A::Redraw;
        }
        if self.approvals.current().is_some() {
            return match self.approvals.handle_key(key) {
                ApprovalUiAction::None => A::Redraw,
                act => A::ApprovalAction(self.active_approval_owner(), act),
            };
        }
        if self.palette.is_open() {
            match self.palette.handle_key(key) {
                PaletteAction::Dismiss => return A::Redraw,
                PaletteAction::Insert(t) => return self.apply_palette(&t),
                PaletteAction::Submit(t) => {
                    self.composer.set_text_and_cursor(t, 0);
                    return self.composer.submit().map_or(A::Redraw, |s| self.route(s));
                }
                PaletteAction::None if matches!(key.code, K::Up | K::Down) => return A::Redraw,
                PaletteAction::None => {}
            }
        }
        let ctrl = key.modifiers.contains(M::CONTROL);
        let alt = key.modifiers.contains(M::ALT);
        let busy = self.is_busy();
        match key.code {
            K::Char('d') if ctrl && self.composer.text().is_empty() => return A::Quit,
            K::Char('c') if ctrl && busy => return A::CancelActive,
            K::Char('c') if ctrl => {
                if self.composer.text().is_empty() {
                    return A::Quit;
                }
                self.composer.set_text_and_cursor(String::new(), 0);
                return A::Redraw;
            }
            K::Char('o') if ctrl => {
                self.expand_tools = !self.expand_tools;
                return A::Redraw;
            }
            K::Char('g') if ctrl => return A::OpenExternalEditor,
            K::BackTab => return A::CycleReasoning,
            K::Enter if alt && busy => {
                let raw = self.composer.text().trim().to_owned();
                if raw.is_empty() {
                    return A::None;
                }
                self.composer.set_text_and_cursor(String::new(), 0);
                self.queued_followups.push_back(raw.clone());
                return A::QueueFollowUp(raw);
            }
            K::Up if alt && !self.queued_followups.is_empty() => {
                if let Some(q) = self.queued_followups.pop_back() {
                    let l = q.len();
                    self.composer.set_text_and_cursor(q, l);
                }
                return A::Redraw;
            }
            K::Left | K::Char('b') | K::Right | K::Char('f') if alt && self.threads.len() > 1 => {
                let step = [1, -1][usize::from(matches!(key.code, K::Left | K::Char('b')))];
                return A::FocusChanged(self.cycle_focus(step));
            }
            K::Esc if self.btw_card.is_some() => {
                self.last_esc = None;
                if self
                    .btw_card
                    .as_ref()
                    .is_some_and(SoloBtwCard::is_in_flight)
                {
                    return A::CancelBtw;
                }
                self.btw_card = None;
                return A::DismissBtw;
            }
            K::Esc if busy => {
                self.last_esc = None;
                return A::CancelActive;
            }
            K::Esc => {
                let now = Instant::now();
                let hit = self
                    .last_esc
                    .is_some_and(|p| now.duration_since(p) <= DOUBLE_ESC);
                self.last_esc = (!hit).then_some(now);
                return if hit { A::OpenRewindPicker } else { A::Redraw };
            }
            _ => {}
        }
        let act = self.composer.handle_key(key);
        if let Some(t) = self.composer.active_slash_trigger() {
            self.palette.open_slash(t.query);
        } else if let Some(t) = self.composer.active_at_trigger() {
            self.palette.open_at_file(t.query);
        } else if matches!(act, ComposerAction::OpenPalette) {
            self.palette.open_slash("");
        } else {
            self.palette.close();
        }
        match act {
            ComposerAction::Submit(s) => self.route(s),
            ComposerAction::CancelTurn => A::CancelActive,
            ComposerAction::None => A::None,
            _ => A::Redraw,
        }
    }
    fn route(&mut self, sub: ComposerSubmission) -> SoloKeyAction {
        match (&self.focus, &sub) {
            (ThreadFocus::Worker(n), ComposerSubmission::Prompt(t)) => {
                SoloKeyAction::SendWorker(n.clone(), t.clone())
            }
            (ThreadFocus::Main, ComposerSubmission::Prompt(t)) if self.is_busy() => {
                SoloKeyAction::SteerMain(t.clone())
            }
            _ => SoloKeyAction::SubmitMain(sub),
        }
    }
    fn apply_palette(&mut self, text: &str) -> SoloKeyAction {
        let c = &mut self.composer;
        if let Some(t) = c.active_slash_trigger() {
            c.apply_completion(t.start_byte, t.end_byte, text);
        } else if let Some(t) = c.active_at_trigger() {
            let q = ["", "\""][usize::from(text.contains(' '))];
            c.apply_completion(t.start_byte, t.end_byte, &format!("@{q}{text}{q} "));
        } else {
            c.set_text_and_cursor(text.to_owned(), text.len());
        }
        SoloKeyAction::Redraw
    }
    pub fn render_viewport(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if area.width == 0 || area.height == 0 {
            return None;
        }
        self.refresh_busy_badge();
        Clear.render(area, buf);
        buf.set_style(area, self.theme.canvas_style());
        let (x, w, mut bot, dim) = (area.x, area.width, area.bottom(), self.theme.dim_style());
        if self.show_agent_strip() && bot > area.y {
            bot -= 1;
            self.render_strip(x, bot, w, buf);
        }
        if bot > area.y {
            bot -= 1;
            paint(buf, x, bot, w, &self.footer.format_line(self.unicode), dim);
        }
        let avail = bot.saturating_sub(area.y);
        let ch = self.composer.desired_height(w).min(avail);
        let comp = Rect::new(x, bot.saturating_sub(ch), w, ch);
        bot = comp.y;
        if let Some(m) = self.notice.as_deref()
            && bot > area.y
        {
            bot -= 1;
            paint(buf, x, bot, w, m, self.theme.warn_style());
        }
        if let Some(h) = self.queued_followups.front()
            && bot > area.y
        {
            bot -= 1;
            let n = self.queued_followups.len();
            let q = format!("queued ({n}): {}  (Alt+Up recall)", h.trim());
            paint(buf, x, bot, w, &q, dim);
        }
        if let Some(card) = self.btw_card.as_ref()
            && bot > area.y
        {
            let ch = card.desired_height(w).min(bot.saturating_sub(area.y));
            if ch >= 2 {
                bot -= ch;
                card.render(Rect::new(x, bot, w, ch), &self.theme, self.unicode, buf);
            }
        }
        let ab = Rect::new(x, area.y, w, bot.saturating_sub(area.y));
        if let Some((es, sel)) = self.rewind_entries.as_ref()
            && ab.height >= 2
            && ab.width >= 8
        {
            let hdr = Style::new().fg(self.theme.focus_accent_color()).bold();
            let title = "Rewind branch (Enter select, Esc cancel)";
            paint(buf, x, ab.y, w, title, hdr);
            let vis = usize::from(ab.height - 1);
            let sc = sel.saturating_sub(vis.saturating_sub(1));
            let ptr = ["> ", "▸ "][usize::from(self.unicode)];
            let act_st = self.theme.active_row_style();
            for (r, e) in es.iter().skip(sc).take(vis).enumerate() {
                let act = sc + r == *sel;
                let m = ["  ", ptr][usize::from(act)];
                let cur = ["", " (current)"][usize::from(e.active)];
                let st = [dim, act_st][usize::from(act)];
                let ln = format!("{m}{}  {}{cur}", e.entry_id, e.label);
                paint(buf, x, ab.y + 1 + r as u16, w, &ln, st);
            }
        } else if self.approvals.current().is_some() && ab.height >= 4 {
            let p = ApprovalPresentation::Pane;
            self.approvals.render(ab, p, &self.theme, true, buf);
        } else if !self.stream.is_empty() && ab.height > 0 {
            let tail = self.stream.uncommitted_lines(usize::from(w), self.sheet());
            let skip = tail.len().saturating_sub(usize::from(ab.height));
            for (r, l) in tail.into_iter().skip(skip).enumerate() {
                buf.set_line(x, ab.y + r as u16, &l, w);
            }
        }
        let foc = self.approvals.current().is_none() && self.rewind_entries.is_none();
        self.composer.render(comp, &self.theme, foc, buf);
        if self.palette.is_open() {
            let _ = self.palette.render(comp, area, &self.theme, buf);
        }
        let cur = self.composer.composer_cursor_position(comp);
        foc.then_some(cur).flatten()
    }
    fn render_strip(&self, x: u16, y: u16, width: u16, buf: &mut Buffer) {
        let sep = [" - ", " · "][usize::from(self.unicode)];
        let dim = self.theme.dim_style();
        let acc = Style::new().fg(self.theme.focus_accent_color());
        let warn = self.theme.badge_style(BadgeKind::Warn);
        let (mut spans, mut blk) = (Vec::new(), 0usize);
        for (i, c) in self.threads.iter().enumerate() {
            blk += usize::from(c.pending_approval);
            if i > 0 {
                spans.push(Span::styled(sep, dim));
            }
            let act = c.id == self.focus.label();
            let g = match self.unicode {
                true => badge_glyph(c.attention, AttentionGlyphSet::Dots),
                false => ["!", "+", "~", "o", "."][c.attention as usize],
            };
            let tag = match c.id.as_str() {
                "main" => "main".into(),
                id => format!("{id} {g}"),
            };
            let lbl = if act { format!("[{tag}]") } else { tag };
            let st = [dim, warn, acc.bold()][if act {
                2
            } else {
                usize::from(c.pending_approval)
            }];
            spans.push(Span::styled(lbl, st));
        }
        if blk > 0 {
            let s = format!("{sep}!{blk}");
            spans.push(Span::styled(s, self.theme.warn_style()));
        }
        if self.unread_mail > 0 {
            let s = format!(" | mail: {}", self.unread_mail);
            spans.push(Span::styled(s, acc));
        }
        buf.set_line(x, y, &Line::from(spans), width);
    }
}

fn paint(buf: &mut Buffer, x: u16, y: u16, w: u16, text: &str, style: Style) {
    let uw = usize::from(w);
    buf.set_stringn(x, y, truncate_end(text, uw), uw, style);
}
fn tok(n: u64) -> String {
    match n {
        1_000_000.. => format!("{:.1}M", n as f64 / 1e6),
        1_000.. => format!("{:.1}k", n as f64 / 1e3),
        _ => n.to_string(),
    }
}
pub fn detect_git_branch_dirty(cwd: &Path) -> (Option<String>, bool) {
    let run = |a: &[&str]| Command::new("git").args(a).current_dir(cwd).output().ok();
    let Some(o) = run(&["rev-parse", "--abbrev-ref", "HEAD"]).filter(|o| o.status.success()) else {
        return (None, false);
    };
    let b = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    let st = run(&["status", "--porcelain", "--untracked-files=no"]).filter(|o| o.status.success());
    (
        (!b.is_empty()).then_some(b),
        st.is_some_and(|x| !x.stdout.is_empty()),
    )
}
