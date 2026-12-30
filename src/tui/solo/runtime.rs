//! Event loop, background runner, subagent/mailbox polling, `/rewind`, and `Ctrl-G` editor (`ZPT-012`).
#![forbid(unsafe_code)]

use std::{collections::BTreeMap, path::*, sync::*, time::*};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::text::Line;
use serde_json::{Value, json};

use crate::{
    approval::*,
    backend::*,
    core::btw::{BtwEngine, BtwHandle, BtwRunnerFn},
    core::*,
    dag::{self, DagStore, SubagentShutdownGuard},
    error::ZenpiError,
    protocol::*,
    runtime::*,
    session::*,
    slash::{
        self, AgentControlAction as AgAct, ApproveDecision, MailControlAction as MlAct,
        RewindControlAction, SlashCommand as Sc, format as sf,
    },
    synergy::btw_contract::{BtwEvent, BtwRequest},
    tools::{SessionMailReadTool, SessionMailSendTool, Tool, ToolContext},
    tui::{
        approvals::*,
        composer::ComposerSubmission as Sub,
        inline_term::*,
        keys::terminal_clipboard_sequence,
        solo::{
            btw::{
                SoloBtwCard, SoloBtwCommand, empty_solo_lineage_snapshot, parse_solo_btw_command,
            },
            view::*,
        },
        stream_commit::*,
        terminal::*,
        theme::Attention,
        transcript::*,
    },
};

const POLL: Duration = Duration::from_millis(25);
const MAIL_STAT: Duration = Duration::from_secs(1);
const WORKER_POLL: Duration = Duration::from_millis(120);
const GRACE: Duration = Duration::from_millis(250);
const WB_ONLY: &str = "Workbench-only command; launch `zenpi --mode tui`.";

#[derive(Clone, Debug)]
pub struct SoloConfig {
    pub unicode: bool,
    pub cwd: PathBuf,
}
impl Default for SoloConfig {
    fn default() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self { unicode: true, cwd }
    }
}

enum Ev {
    Delta(String),
    Tool(String, Option<String>, bool),
    Usage(Usage),
    Warn(String),
}
type Req = (String, mpsc::Sender<Ev>);
type RunFn = Box<dyn Fn(Req, CancellationToken) -> Result<ProcessResult, AgentError> + Send + Sync>;

pub fn run_solo(agent: Agent, config: SoloConfig) -> Result<(), ZenpiError> {
    let mut guard = TerminalGuard::enter_mode(ScreenMode::InlineMain).map_err(zerr)?;
    let mut term = InlineTerminal::new(CrosstermInlineBackend::stdout()).map_err(zerr)?;
    let res = run_loop(agent, config, &mut term, None, Some(&mut guard));
    let _ = term.clear_viewport();
    res.map(|_| ())
}
pub fn run_solo_with_backend<B: InlineBackend>(
    agent: Agent,
    config: SoloConfig,
    backend: B,
    events: mpsc::Receiver<Event>,
) -> Result<(SoloShellState, InlineTerminal<B>), ZenpiError> {
    let mut term = InlineTerminal::new(backend).map_err(zerr)?;
    let st = run_loop(agent, config, &mut term, Some(events), None)?;
    Ok((st, term))
}
fn zerr(e: impl std::fmt::Display) -> ZenpiError {
    ZenpiError::arguments(e.to_string())
}

struct Ctx<'a, B: InlineBackend> {
    st: SoloShellState,
    ag: Arc<Mutex<Agent>>,
    cwd: PathBuf,
    term: &'a mut InlineTerminal<B>,
    run: BackgroundRunner<Req, ProcessResult, AgentError, RunFn>,
    job: Option<JobId>,
    rx: Option<mpsc::Receiver<Ev>>,
    coord: Option<ApprovalCoordinator>,
    guard: Option<&'a mut TerminalGuard>,
    last_tool: String,
    streamed: bool,
    mail_stamp: Option<(u64, Option<SystemTime>)>,
    btw_engine: BtwEngine,
    btw_handle: Option<BtwHandle>,
    btw_rx: Option<mpsc::Receiver<BtwEvent>>,
    btw_seq: u64,
}

fn run_loop<B: InlineBackend>(
    agent: Agent,
    cfg: SoloConfig,
    term: &mut InlineTerminal<B>,
    script: Option<mpsc::Receiver<Event>>,
    guard: Option<&mut TerminalGuard>,
) -> Result<SoloShellState, ZenpiError> {
    let _shut = SubagentShutdownGuard::new(GRACE);
    let coord = agent.approval_coordinator();
    let (sid, cwd_s) = (agent.session().session_id(), cfg.cwd.display().to_string());
    let _ = LiveSessionRegistry::default().register(sid, 1, cwd_s, unix_time_ms());
    let model = agent.snapshot().model.unwrap_or_default();
    let mut st = SoloShellState::new(abbrev(&cfg.cwd), model, cfg.unicode);
    (st.footer.git_branch, st.footer.git_dirty) = detect_git_branch_dirty(&cfg.cwd);
    refresh_footer(&mut st, &agent);
    let q = crate::tui::FileCompletionQuery {
        root: cfg.cwd.clone(),
        input: String::new(),
        prefix: String::new(),
        path: String::new(),
        raw_selection: false,
    };
    if let Ok(r) = crate::tui::complete_file_query(&q, || false) {
        let fs = r.entries.into_iter().map(|e| e.input).collect();
        st.palette.set_workspace_files(fs);
    }
    let ag = Arc::new(Mutex::new(agent));
    let ag_w = Arc::clone(&ag);
    let worker: RunFn = Box::new(move |(text, tx), cancel| {
        let mut a = ag_w
            .lock()
            .map_err(|_| AgentError::InvalidTurn("lock".into()))?;
        let ttx = tx.clone();
        let sink = Arc::new(move |ev| match ev {
            AgentEvent::ToolCall { call_id, tool, .. } => {
                let _ = ttx.send(Ev::Tool(call_id, Some(tool), true));
            }
            AgentEvent::ToolResult {
                call_id, success, ..
            } => {
                let _ = ttx.send(Ev::Tool(call_id, None, success));
            }
            AgentEvent::Warning { message } => {
                let _ = ttx.send(Ev::Warn(message));
            }
            _ => {}
        });
        let mut on_ev = |ev| {
            if let ProviderEvent::TextDelta { delta } = ev {
                let _ = tx.send(Ev::Delta(delta));
            } else if let ProviderEvent::Usage { usage } = ev {
                let _ = tx.send(Ev::Usage(usage));
            }
            Ok(())
        };
        let out = a.with_live_tool_events(sink, |x| {
            let r = TurnInputRequest::new(text);
            x.process_with_cancel_and_events(r, || cancel.is_cancelled(), &mut on_ev)
        })?;
        cancel.mark_completed();
        Ok(out)
    });
    let mut c = Ctx {
        st,
        ag,
        cwd: cfg.cwd,
        term,
        run: BackgroundRunner::spawn(worker, RuntimeConfig::default()),
        coord,
        guard,
        job: None,
        rx: None,
        last_tool: "tool".into(),
        streamed: false,
        mail_stamp: None,
        btw_engine: BtwEngine::default(),
        btw_handle: None,
        btw_rx: None,
        btw_seq: 0,
    };
    let mut lm = Instant::now() - MAIL_STAT;
    let mut lw = Instant::now() - WORKER_POLL;
    let mut dirty = true;
    let eof = Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    let _ = c.term.emit_osc133_prompt_start();
    loop {
        dirty |= c.tick(&mut lw, &mut lm);
        if c.st.is_busy() || dirty {
            let (cols, rows) = c.term.size();
            let mut cur = None;
            let h = c.st.desired_viewport_height(cols, rows);
            let st = &mut c.st;
            c.term
                .draw_viewport(h, |a, b| cur = st.render_viewport(a, b))
                .map_err(zerr)?;
            c.term.set_cursor(cur);
            dirty = false;
        }
        let ev = match script.as_ref() {
            None => event::poll(POLL)
                .map_err(zerr)?
                .then(event::read)
                .transpose()
                .map_err(zerr)?,
            Some(ch) => match ch.recv_timeout(POLL) {
                Ok(e) => Some(e),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => Some(eof.clone()),
            },
        };
        let Some(ev) = ev else { continue };
        dirty = true;
        match ev {
            Event::Resize(cols, rows) => {
                let _ = c.term.handle_resize(cols, rows);
            }
            Event::Paste(t) => {
                c.st.notice = c.st.composer.try_insert_paste(&t).err().map(str::to_owned);
            }
            Event::Key(k) if k.kind == KeyEventKind::Press => {
                let act = c.st.handle_key(k);
                if matches!(act, SoloKeyAction::Quit) {
                    break;
                }
                if let Err(m) = c.run_action(act) {
                    c.st.notice = Some(m);
                }
            }
            _ => dirty = false,
        }
    }
    c.cancel_btw();
    c.cancel_main();
    let _ = c.run.shutdown_and_join_with_grace(GRACE);
    Ok(c.st)
}

impl<B: InlineBackend> Ctx<'_, B> {
    fn w(&self) -> usize {
        usize::from(self.term.size().0).max(1)
    }
    fn cancel_main(&mut self) {
        if let Some(id) = self.job {
            let _ = self.run.try_cancel(id);
        }
    }
    fn cancel_btw(&mut self) {
        if let Some(handle) = self.btw_handle.take() {
            handle.cancel();
            let receipt = handle.join();
            if let Some(card) = self.st.btw_card.as_mut() {
                card.apply_receipt(&receipt);
            }
        }
        self.btw_rx = None;
    }
    fn emit(&mut self, ls: &[Line<'static>]) {
        if !ls.is_empty() {
            let _ = self.term.insert_history_lines(ls);
        }
    }
    fn emit_dim(&mut self, t: &str) {
        let st = self.st.theme.dim_style();
        let ls: Vec<_> = t
            .lines()
            .take(24)
            .map(|l| Line::styled(l.to_owned(), st))
            .collect();
        self.emit(&ls);
    }
    fn emit_sub(&mut self, id: &str, att: Attention, m: &str) {
        let (w, u) = (self.w(), self.st.unicode);
        self.emit(&render_subagent_card(id, att, m, w, &self.st.theme, u));
    }
    fn emit_card(&mut self, title: &str, sum: &str, row: &str) {
        let (w, u) = (self.w(), self.st.unicode);
        self.emit(&render_trajectory_card(
            title,
            sum,
            &[row],
            w,
            &self.st.theme,
            u,
        ));
    }
    fn tick(&mut self, lw: &mut Instant, lm: &mut Instant) -> bool {
        let (mut dirty, w, sh) = (false, self.w(), self.st.sheet());
        while let Some(m) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            dirty = true;
            match m {
                Ev::Delta(d) => {
                    self.streamed = true;
                    let c = self.st.stream.push_delta(&d, w, sh);
                    self.emit(&c);
                }
                Ev::Tool(call_id, nm, ok) => {
                    let status = match nm {
                        Some(n) => {
                            self.last_tool = n;
                            ToolCardStatus::Running
                        }
                        None => [ToolCardStatus::Failed, ToolCardStatus::Success][usize::from(ok)],
                    };
                    let tool_name = self.last_tool.clone();
                    let (target, output) = (String::new(), String::new());
                    let c = ToolCard {
                        call_id,
                        tool_name,
                        target,
                        status,
                        output,
                    };
                    let (ex, u) = (self.st.expand_tools, self.st.unicode);
                    self.emit(&render_tool_card(&c, ex, w, &self.st.theme, u));
                }
                Ev::Usage(u) => {
                    self.st.footer.input_tokens += u.input_tokens;
                    self.st.footer.output_tokens += u.output_tokens;
                    self.st.footer.cache_read_tokens += u.cache_read_tokens;
                }
                Ev::Warn(m) => self.emit(&[Line::styled(m, self.st.theme.warn_style())]),
            }
        }
        while let Some(ev) = self.btw_rx.as_ref().and_then(|r| r.try_recv().ok()) {
            dirty = true;
            let terminal = matches!(
                ev,
                BtwEvent::Completed { .. } | BtwEvent::Cancelled { .. } | BtwEvent::Failed { .. }
            );
            if let Some(card) = self.st.btw_card.as_mut() {
                card.apply_event(&ev);
                if matches!(ev, BtwEvent::Completed { .. }) && !card.answer.is_empty() {
                    self.st.last_btw_answer = Some(card.answer.clone());
                }
            }
            if terminal {
                if let Some(handle) = self.btw_handle.take() {
                    let receipt = handle.join();
                    if !receipt.answer.is_empty() {
                        self.st.last_btw_answer = Some(receipt.answer.clone());
                    }
                    if let Some(card) = self.st.btw_card.as_mut() {
                        card.apply_receipt(&receipt);
                    }
                }
                self.btw_rx = None;
            }
        }
        if let Some(c) = self.coord.as_ref() {
            for r in c.drain_pending() {
                self.st.push_approval(&r, None);
                dirty = true;
            }
        }
        while let Ok(RuntimeEvent::Completed { id, outcome }) = self.run.try_next_event() {
            if self.job == Some(id) {
                (self.job, self.rx) = (None, None);
                self.finish_job(outcome);
                if let Some(n) = self.st.queued_followups.pop_front() {
                    self.start_turn(n);
                }
                dirty = true;
            }
        }
        if lw.elapsed() >= WORKER_POLL {
            *lw = Instant::now();
            let (snaps, prev) = (dag::worker_snapshots(), self.st.threads.len());
            for sn in &snaps {
                if let Some(req) = &sn.pending_request {
                    let items = self.st.approvals.queue();
                    if !items.iter().any(|i| i.request_id == req.request_id) {
                        self.st
                            .push_approval(req, Some(sn.preview.agent_id.clone()));
                        dirty = true;
                    }
                }
            }
            self.st.sync_workers(&snaps);
            dirty |= self.st.threads.len() != prev;
        }
        if lm.elapsed() >= MAIL_STAT {
            *lm = Instant::now();
            dirty |= self.poll_mailbox();
        }
        dirty
    }
    fn finish_job(&mut self, outcome: JobOutcome<ProcessResult, AgentError>) {
        let (w, sh, es) = (self.w(), self.st.sheet(), self.st.theme.error_style());
        let tail = self.st.stream.finish(w, sh);
        self.emit(&tail);
        match outcome {
            JobOutcome::Succeeded(r) if !self.streamed => {
                if let Some(t) = r.assistant
                    && !t.content.is_empty()
                {
                    let ls = crate::render::render_markdown_with_theme(&t.content, w, sh);
                    self.emit(&ls);
                }
            }
            JobOutcome::Succeeded(_) => {}
            JobOutcome::Failed(e) => self.emit(&[Line::styled(format!("error: {e}"), es)]),
            JobOutcome::Cancelled => self.emit_dim("cancelled"),
            JobOutcome::Panicked => self.emit(&[Line::styled("error: worker panicked", es)]),
        }
        let _ = self.term.emit_osc133_command_done();
        if let Ok(ag) = self.ag.try_lock() {
            refresh_footer(&mut self.st, &ag);
        }
        self.streamed = false;
        self.st.set_busy(false, "");
    }
    fn poll_mailbox(&mut self) -> bool {
        let Ok(ag) = self.ag.try_lock() else {
            return false;
        };
        let sp = ag.session().path();
        let Ok(mbp) = mailbox_path(sp) else {
            return false;
        };
        let cur = std::fs::metadata(&mbp)
            .ok()
            .map(|m| (m.len(), m.modified().ok()));
        if cur == self.mail_stamp {
            return false;
        }
        self.mail_stamp = cur;
        let mb = SessionMailbox::open(sp).and_then(|m| m.list(ag.session(), 0, 64, unix_time_ms()));
        let queued = |m: &MailboxMessage| matches!(m.status, MailboxStatus::Queued);
        let u = mb.map_or(0, |p| p.messages.iter().filter(|m| queued(m)).count());
        std::mem::replace(&mut self.st.unread_mail, u) != u
    }
    fn start_turn(&mut self, text: String) {
        let _ = self.term.emit_osc133_command_start();
        let (w, u) = (self.w(), self.st.unicode);
        self.emit(&render_user_card(&text, w, &self.st.theme, u));
        let _ = self.term.emit_osc133_output_start();
        let (tx, r) = mpsc::channel();
        match self.run.try_submit((text, tx)) {
            Ok(id) => {
                (self.job, self.rx, self.streamed) = (Some(id), Some(r), false);
                self.st.set_busy(true, "thinking");
            }
            Err(e) => self.st.notice = Some(format!("submit failed: {e}")),
        }
    }
    fn run_action(&mut self, act: SoloKeyAction) -> Result<(), String> {
        use SoloKeyAction as A;
        match act {
            A::SubmitMain(Sub::Prompt(t)) => self.start_turn(t),
            A::SubmitMain(Sub::ShellCommand { .. }) => return Err(WB_ONLY.into()),
            A::SubmitMain(Sub::SlashCommand(i)) => self.handle_slash(&i)?,
            A::SteerMain(t) => {
                let (w, u, s) = (self.w(), self.st.unicode, format!("[steer] {t}"));
                self.emit(&render_user_card(&s, w, &self.st.theme, u));
                self.st.queued_followups.push_front(t);
                self.cancel_main();
            }
            A::SendWorker(n, t) => {
                self.emit_sub(&n, Attention::Working, &format!("→ {t}"));
                if !dag::send_to_worker(&n, &t)? {
                    return Err(format!("worker `{n}` is not live"));
                }
            }
            A::CancelActive => match &self.st.focus {
                ThreadFocus::Worker(n) => {
                    let _ = dag::cancel_worker(n, &worker_tid(n), Some("cancelled"));
                }
                ThreadFocus::Main => self.cancel_main(),
            },
            A::CancelBtw => {
                self.cancel_btw();
                self.st.notice = Some("btw cancelled".into());
            }
            A::DismissBtw => {
                if self
                    .btw_handle
                    .as_ref()
                    .is_some_and(BtwHandle::is_cancelled)
                {
                    self.cancel_btw();
                }
            }
            A::ApprovalAction(w, a) => self.resolve_approval(w.as_deref(), a)?,
            A::FocusChanged(ThreadFocus::Worker(n)) => dag::mark_worker_seen(&n),
            A::OpenRewindPicker => self.open_rewind()?,
            A::RewindSelect(id) => self.perform_rewind(&id)?,
            A::CycleReasoning => {
                if let Ok(mut a) = self.ag.try_lock()
                    && let Ok(c) = a.reasoning_choices()
                    && !c.is_empty()
                {
                    let cur = a.reasoning_effort();
                    let pos = c.iter().position(|x| x.as_deref() == cur);
                    let next = c[pos.map_or(0, |i| (i + 1) % c.len())].clone();
                    if a.set_reasoning_effort(next.clone()).is_ok() {
                        self.st.footer.reasoning_effort = next;
                    }
                }
            }
            A::OpenExternalEditor => self.run_editor()?,
            _ => {}
        }
        Ok(())
    }
    fn open_rewind(&mut self) -> Result<(), String> {
        let ag = self
            .ag
            .try_lock()
            .map_err(|_| "Rewind requires an idle agent")?;
        self.st.open_rewind_picker(collect_rewind(&ag));
        Ok(())
    }
    fn resolve_approval(
        &mut self,
        worker: Option<&str>,
        act: ApprovalUiAction,
    ) -> Result<(), String> {
        let id = match &act {
            ApprovalUiAction::ApproveOnce { request_id, .. }
            | ApprovalUiAction::ApproveRemember { request_id, .. }
            | ApprovalUiAction::Deny { request_id, .. } => request_id.clone(),
            ApprovalUiAction::RefreshStale { request_id } => {
                return Err(format!(
                    "Approval {request_id} preview is stale; deny and retry"
                ));
            }
            _ => return Ok(()),
        };
        if let Some(n) = worker {
            if let Some(r) = act.to_bridge_reply() {
                let note = r.note.as_deref();
                dag::approve_worker(n, &r.request_id, r.decision, r.remember, &r.digest, note)?;
                self.st.remove_approval(&id);
                self.emit_sub(n, Attention::Working, "approval sent");
            }
        } else if let (Some(c), Some(resp)) = (self.coord.as_ref(), act.to_approval_response()) {
            c.respond(resp).map_err(|e| e.to_string())?;
            self.st.remove_approval(&id);
        }
        Ok(())
    }
    fn handle_slash(&mut self, input: &str) -> Result<(), String> {
        if let Some(r) = parse_solo_btw_command(input) {
            return match r? {
                SoloBtwCommand::Ask(q) => self.start_solo_btw(q),
                SoloBtwCommand::Cancel => {
                    self.cancel_btw();
                    self.st.notice = Some("btw cancelled".into());
                    Ok(())
                }
                SoloBtwCommand::Copy => self.copy_solo_btw(),
            };
        }
        if let Some(r) = slash::cost_control(input) {
            r?;
            if let Ok(a) = self.ag.try_lock() {
                refresh_footer(&mut self.st, &a);
            }
            let f = &self.st.footer;
            let (c, i, o) = (f.cost_usd, f.input_tokens, f.output_tokens);
            let s = format!("${c:.4} · in {i} · out {o} · cache {}", f.cache_read_tokens);
            self.emit_card("cost", &s, &format!("model: {}", f.model));
            return Ok(());
        }
        if let Some(r) = slash::rewind_control(input) {
            return match r? {
                RewindControlAction::Picker => self.open_rewind(),
                RewindControlAction::Select { entry_id } => self.perform_rewind(&entry_id),
            };
        }
        if let Some(r) = slash::agent_control(input) {
            return self.handle_agent_cmd(r?);
        }
        if let Some(r) = slash::mail_control(input) {
            return self.handle_mail_cmd(r?);
        }
        let Some(cmd) = slash::parse(input).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        match cmd {
            Sc::Layout { .. }
            | Sc::Pane { .. }
            | Sc::Dashboard
            | Sc::Ssh { .. }
            | Sc::Project { .. }
            | Sc::Worktree { .. } => return Err(WB_ONLY.into()),
            Sc::Help { topic } => {
                let h = slash::help(topic.as_deref()).unwrap_or_else(|| "Unknown topic".into());
                self.emit_dim(&h);
            }
            Sc::Trajectory => {
                let (s, r) = {
                    let a = self.ag.try_lock().map_err(|_| "Agent is busy")?;
                    let t = crate::trajectory::Trajectory::from_turns(a.history(), None);
                    let x = &t.stats;
                    let s = format!(
                        "{} reqs · in {} · out {} · cache {}",
                        x.requests, x.input_tokens, x.output_tokens, x.cache_read_tokens
                    );
                    (s, format!("turns: {}", t.turns.len()))
                };
                self.emit_card("trajectory", &s, &r);
            }
            _ => return Err(format!("Unsupported in --solo: `{input}`")),
        }
        Ok(())
    }
    fn start_solo_btw(&mut self, question: String) -> Result<(), String> {
        self.cancel_btw();
        self.btw_seq = self.btw_seq.saturating_add(1);
        let req_id = format!("solo-btw-{}", self.btw_seq);
        let (sid, prefix, spine, fallback_ctx) = match self.ag.try_lock() {
            Ok(ag) => {
                let sid = ag.session().session_id().to_owned();
                let (snap, sp) = ag
                    .session()
                    .lineage_snapshot()
                    .unwrap_or_else(empty_solo_lineage_snapshot);
                let turns = ag.history().len();
                (sid, snap, sp, format!("{turns} turns in parent session"))
            }
            Err(_) => {
                let (snap, sp) = empty_solo_lineage_snapshot();
                ("solo-active".into(), snap, sp, "main turn active".into())
            }
        };
        let shared_extents = prefix.extent_count();
        let req = BtwRequest::new(req_id.clone(), sid, question.clone());
        let (tx, rx) = mpsc::channel();
        let on_event: Arc<dyn Fn(BtwEvent) + Send + Sync> = Arc::new(move |ev| {
            let _ = tx.send(ev);
        });
        let runner: BtwRunnerFn = Arc::new(move |r, snap, sp, _agent, cancelled, emit| {
            if cancelled() {
                return Err("cancelled".into());
            }
            let latest = sp
                .last()
                .and_then(|e| snap.frame_view(e).ok())
                .map(|v| v.content_utf8().chars().take(120).collect::<String>())
                .unwrap_or_else(|| fallback_ctx.clone());
            let answer = format!(
                "{} — context: {} (extents={})",
                r.question,
                latest,
                snap.extent_count()
            );
            emit(BtwEvent::TextDelta {
                request_id: r.request_id.clone(),
                delta: answer.clone(),
            });
            Ok(answer)
        });
        let handle = self
            .btw_engine
            .spawn_read_only(req, prefix, spine, runner, Some(on_event))
            .map_err(|e| e.to_string())?;
        self.btw_handle = Some(handle);
        self.btw_rx = Some(rx);
        self.st.btw_card = Some(SoloBtwCard::new(req_id, question, shared_extents));
        Ok(())
    }
    fn copy_solo_btw(&mut self) -> Result<(), String> {
        let answer = self
            .st
            .btw_card
            .as_ref()
            .filter(|c| !c.answer.trim().is_empty())
            .map(|c| c.answer.clone())
            .or_else(|| self.st.last_btw_answer.clone())
            .ok_or_else(|| "No /btw answer available to copy".to_owned())?;
        let seq = terminal_clipboard_sequence(&answer)?;
        let _ = self.term.backend_mut().write_raw(seq.as_bytes());
        let _ = self.term.backend_mut().flush();
        self.st.last_copied_btw = Some(answer);
        self.st.notice = Some("copied /btw answer".into());
        Ok(())
    }
    fn handle_agent_cmd(&mut self, act: AgAct) -> Result<(), String> {
        match act {
            AgAct::List | AgAct::Status { .. } => {
                let snaps = dag::worker_snapshots();
                self.st.sync_workers(&snaps);
                if snaps.is_empty() {
                    self.emit_sub("main", Attention::IdleSeen, "no child subagents running");
                }
                for x in &snaps {
                    let att = Attention::from_agent_status(x.preview.status, x.unread_events == 0);
                    let tail = x
                        .preview
                        .recent_lines
                        .last()
                        .map_or("running", String::as_str);
                    self.emit_sub(&x.preview.agent_id, att, tail);
                }
            }
            AgAct::Focus { node } => {
                if !self.st.focus_thread(&node) {
                    return Err(format!("Unknown thread: {node}"));
                }
                if node != "main" {
                    dag::mark_worker_seen(&node);
                }
                self.st.notice = Some(format!("Focused thread: {node}"));
            }
            AgAct::Spawn { node, prompt } => {
                let base = self.cwd.join(".zenpi");
                let st = DagStore::at(base.join("dag.json"));
                let _ = st.upsert("main", None);
                st.spawn_child(&node, Some("main"))?;
                let pid = dag::spawn_worker(&st, &node, &prompt, &base.join("workers"))?;
                let _ = st.assign_worker(&node, &format!("pid:{pid}"));
                self.st.sync_workers(&dag::worker_snapshots());
                self.emit_sub(&node, Attention::Working, &format!("spawned (pid {pid})"));
            }
            AgAct::Send { node, text } => {
                if !dag::send_to_worker(&node, &text)? {
                    return Err(format!("worker `{node}` is not live"));
                }
                self.emit_sub(&node, Attention::Working, &format!("→ {text}"));
            }
            AgAct::Approve {
                node,
                decision,
                note,
            } => {
                let snaps = dag::worker_snapshots();
                let req = snaps
                    .into_iter()
                    .find(|x| x.preview.agent_id == node)
                    .and_then(|x| x.pending_request)
                    .ok_or_else(|| format!("worker `{node}` has no pending approval"))?;
                let d = [ApprovalDecision::Allow, ApprovalDecision::Deny]
                    [usize::from(matches!(decision, ApproveDecision::Deny))];
                let rem = matches!(decision, ApproveDecision::Always);
                let dig = req.digest().unwrap_or_default();
                dag::approve_worker(&node, &req.request_id, d, rem, &dig, note.as_deref())?;
                self.st.remove_approval(&req.request_id);
                self.emit_sub(&node, Attention::Working, "approval sent");
            }
            AgAct::Cancel { node, reason } => {
                if !dag::cancel_worker(&node, &worker_tid(&node), reason.as_deref())? {
                    return Err(format!("worker `{node}` is not live"));
                }
                self.st.notice = Some(format!("Cancelled {node}"));
            }
        }
        Ok(())
    }
    fn handle_mail_cmd(&mut self, act: MlAct) -> Result<(), String> {
        let is_list = matches!(act, MlAct::List);
        let is_sess = matches!(act, MlAct::Sessions);
        let v = {
            let ag = self
                .ag
                .try_lock()
                .map_err(|_| "mail requires an idle agent")?;
            let (s, cwd) = (ag.session(), &self.cwd);
            match act {
                MlAct::Sessions => mail(s, cwd, false, json!({"action": "list_sessions"}))?,
                MlAct::List => mail(s, cwd, false, json!({"action": "inbox"}))?,
                MlAct::Send { session_id, text } => {
                    let a = json!({"action": "send", "to_session_id": session_id, "text": text});
                    mail(s, cwd, true, a)?
                }
                MlAct::Reply { message_id, text } => {
                    let mb = SessionMailbox::open(s.path()).map_err(|e| e.to_string())?;
                    let o = mb
                        .find_message(s, &message_id, unix_time_ms())
                        .map_err(|e| e.to_string())?;
                    let a = json!({"action": "reply", "to_session_id": o.sender_session_id, "text": text, "in_reply_to": o.digest});
                    mail(s, cwd, true, a)?
                }
            }
        };
        if is_list && let Some(arr) = v["messages"].as_array() {
            self.st.unread_mail = arr.iter().filter(|m| m["status"] == "queued").count();
        }
        let fmt = [sf::format_mail_card, sf::format_sessions_card][usize::from(is_sess)];
        self.emit_dim(&fmt(&v));
        Ok(())
    }
    fn perform_rewind(&mut self, id: &str) -> Result<(), String> {
        {
            let mut a = self.ag.try_lock().map_err(|_| "Agent is busy")?;
            let sid = a.session().session_id().to_owned();
            let mk = |tag, tree| TreeRequest {
                schema_version: PROTOCOL_VERSION,
                id: format!("solo-{tag}-{}", unix_time_ms()),
                kind: "tree".into(),
                session_id: sid.clone(),
                tree,
            };
            let _ = a.tree_request(mk("en", TreeAction::Enable {}), &|| false);
            let leaf = (id != "root").then(|| id.to_owned());
            let sel = mk("rw", TreeAction::Select { leaf });
            a.tree_request(sel, &|| false)
                .map_err(|e| format!("rewind failed: {e}"))?;
            refresh_footer(&mut self.st, &a);
        }
        self.emit_dim(&format!("rewound to {id}"));
        Ok(())
    }
    #[cfg(unix)]
    fn run_editor(&mut self) -> Result<(), String> {
        let g = self
            .guard
            .as_deref_mut()
            .ok_or("External editor needs TTY")?;
        let env: BTreeMap<_, _> = std::env::vars_os().collect();
        let cmd = crate::config::resolve_editor_command(&env)?;
        let txt = self.st.composer.text();
        let prep = crate::external_editor::PreparedEditor::new(txt, &cmd, &self.cwd)?;
        let _ = self.term.clear_viewport();
        if let Err(e) = g.suspend_for_editor(event::reset_event_reader) {
            let _ = prep.reject(e.to_string());
            return Err(e.to_string());
        }
        let mut x = crate::external_editor::EditorSession::start(prep)?;
        let ed = loop {
            if let Some(r) = x.poll() {
                break r;
            }
            std::thread::sleep(POLL);
        };
        let _ = g.resume_after_editor(event::reset_event_reader);
        let t = ed?;
        let l = t.len();
        self.st.composer.set_text_and_cursor(t, l);
        Ok(())
    }
    #[cfg(not(unix))]
    fn run_editor(&mut self) -> Result<(), String> {
        Err("External editor requires Unix".into())
    }
}

fn mail(s: &SessionStore, cwd: &Path, send: bool, args: Value) -> Result<Value, String> {
    let ctx = ToolContext::new(cwd).map_err(|e| e.to_string())?;
    let ctx = ctx.with_session_binding(s.path().to_path_buf(), s.session_id().to_owned());
    let map = args.as_object().cloned().unwrap_or_default();
    let tools: [&dyn Tool; 2] = [&SessionMailReadTool, &SessionMailSendTool];
    tools[usize::from(send)]
        .invoke(&ctx, &map)
        .map_err(|e| e.to_string())
}
fn worker_tid(id: &str) -> String {
    let snaps = dag::worker_snapshots();
    let w = snaps.iter().find(|x| x.preview.agent_id == id);
    w.and_then(|x| x.preview.active_turn_id.clone())
        .unwrap_or_else(|| format!("{id}-1"))
}
fn collect_rewind(ag: &Agent) -> Vec<RewindEntry> {
    let leaf = ag.session().active_tree_leaf().map(str::to_owned);
    let label = "Start of conversation".into();
    let mut out = vec![RewindEntry {
        entry_id: "root".into(),
        label,
        active: leaf.is_none(),
    }];
    if let Ok(sn) = ag.session().tree_snapshot(&|| false)
        && let Ok(pg) = sn.page(0, 64)
    {
        for n in pg.nodes {
            let (entry_id, a) = (n.entry.id, n.annotation);
            let fb = || format!("{:?} ({})", n.entry.role, n.entry.turn_id);
            let label = a.summary.or(a.name).unwrap_or_else(fb);
            let active = leaf.as_deref() == Some(entry_id.as_str());
            out.push(RewindEntry {
                entry_id,
                label,
                active,
            });
        }
    }
    out
}
fn refresh_footer(s: &mut SoloShellState, ag: &Agent) {
    let snap = ag.snapshot();
    if let Some(m) = snap.model {
        s.footer.model = m;
    }
    s.footer.reasoning_effort = ag.reasoning_effort().map(str::to_owned);
    let st = crate::trajectory::Trajectory::from_turns(ag.history(), None).stats;
    let f = &mut s.footer;
    (f.input_tokens, f.output_tokens) = (st.input_tokens, st.output_tokens);
    f.cache_read_tokens = st.cache_read_tokens;
    let u = Usage {
        input_tokens: st.input_tokens,
        output_tokens: st.output_tokens,
        total_tokens: st.total_tokens(),
        cache_read_tokens: st.cache_read_tokens,
        cache_write_tokens: st.cache_write_tokens,
        reasoning_tokens: st.reasoning_tokens,
    };
    let reg = crate::providers::registry::ModelRegistry::default_static();
    let provs = [
        snap.backend.as_str(),
        "openai",
        "openai-codex",
        "anthropic",
        "google",
    ];
    if let Some(d) = provs
        .into_iter()
        .find_map(|p| reg.resolve(p, &f.model).ok())
    {
        f.cost_usd = d
            .estimate_cost_micro_usd(&u)
            .map_or(0.0, |m| m as f64 / 1e6);
        let cw = d.context_window;
        f.context_percent = (cw > 0).then(|| (st.input_tokens * 100 / cw).min(100) as u8);
    }
}
fn abbrev(p: &Path) -> String {
    let raw = p.display().to_string();
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
    home.and_then(|h| raw.strip_prefix(&h).map(|r| format!("~{r}")))
        .unwrap_or(raw)
}
