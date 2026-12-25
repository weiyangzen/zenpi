//! Background input queues, durable `/new` session worker, and bounded
//! streaming event buffers for the interactive TUI event loop (`ZPT-013`).

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::backend::ProviderEvent;
use crate::core::{Agent, AgentError, AgentEvent, ProcessResult, Turn, TurnRole};
use crate::input_queue::{InputPort, InputQueueReply, InputStatus, InputTicket};
use crate::project_workspace::{NewSessionCommit, NewSessionPlan};
use crate::protocol::{InputQueueAction, InputQueueRequest, PROTOCOL_VERSION};
use crate::runtime::{
    BackgroundRunner, CancellationToken, JobId, JobOutcome, RuntimeConfig, RuntimeEvent,
};
use crate::tui::app::{
    MAX_TUI_PROVIDER_BYTES, MAX_TUI_PROVIDER_EVENTS, MessageRole, ToolRunStatus, TuiScheduledInput,
    TuiState, bound_text,
};
use crate::tui::host::{ProjectRuntimeHost, sync_active_owner};
use crate::tui::workspace::inline_token;
use crate::view_model::ViewEvent;

const MAX_TUI_PENDING_INPUTS: usize = 16;
const MAX_TUI_PENDING_INPUT_BYTES: usize = 256 * 1024;

fn err_s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn unique_stamp(prefix: &str, serial: &mut u64) -> String {
    *serial = serial.saturating_add(1);
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{prefix}-{ns}-{}", *serial)
}

#[derive(Default)]
pub struct TuiInputControls {
    pub(crate) ports: HashMap<String, InputPort>,
    pub(crate) pending: Vec<(String, String, InputTicket)>,
    serial: u64,
}
impl TuiInputControls {
    pub fn remember_owner(&mut self, project: &str, agent: &Agent) {
        self.ports.insert(project.to_owned(), agent.input_port());
    }
    #[cfg(feature = "remote")]
    pub(crate) fn has_pending(&self, project: &str) -> bool {
        self.pending.iter().any(|(p, _, _)| p == project)
    }
    pub fn submit(
        &mut self,
        state: &mut TuiState,
        owner: &Arc<Mutex<Agent>>,
        action: InputQueueAction,
        orig: String,
    ) {
        if let InputQueueAction::Enqueue { text, .. } | InputQueueAction::Edit { text, .. } =
            &action
            && let Err(err) = crate::slash_actions::plain_queue_input(text)
        {
            return Self::show_result(state, Err(err), orig);
        }
        let proj = state.active_project().to_owned();
        let id = unique_stamp("tui", &mut self.serial);
        let mk = |session_id: String, input_queue| InputQueueRequest {
            schema_version: PROTOCOL_VERSION,
            id,
            kind: "input_queue".into(),
            session_id,
            input_queue,
        };
        let res = match owner.try_lock() {
            Ok(mut ag) => {
                self.remember_owner(&proj, &ag);
                let sid = ag.session().session_id().to_owned();
                Some(ag.input_queue_request(mk(sid, action)).map_err(err_s))
            }
            Err(std::sync::TryLockError::WouldBlock) if self.pending.len() >= 32 => Some(Err(
                "Input control capacity exceeded; draft unchanged".into(),
            )),
            Err(std::sync::TryLockError::WouldBlock) => match self.ports.get(&proj) {
                Some(port) => match port.submit(mk(port.session_id(), action)) {
                    Ok(tk) => {
                        self.pending.push((proj, orig.clone(), tk));
                        state.push_message(
                            MessageRole::System,
                            "Input update pending; awaiting durable owner receipt",
                        );
                        None
                    }
                    Err(e) => Some(Err(e)),
                },
                None => Some(Err(
                    "Current project input owner unavailable; draft unchanged".into(),
                )),
            },
            Err(_) => Some(Err("Input owner lock poisoned".into())),
        };
        if let Some(r) = res {
            Self::show_result(state, r, orig);
        }
    }
    fn show_result(state: &mut TuiState, res: Result<InputQueueReply, String>, orig: String) {
        let Ok(reply) = res else {
            state.push_message(
                MessageRole::Error,
                format!("Input update rejected: {}", res.unwrap_err()),
            );
            state.set_rejected_input(orig);
            return;
        };
        state.update_input_queue(&reply);
        let fmt = |q: &crate::input_queue::QueuedInput| {
            let st = match q.status {
                InputStatus::Received => "received",
                InputStatus::Applied => "applied",
                InputStatus::Cancelled => "cancelled",
            };
            format!(
                "{} · {st} · rev {} · {:?}\n{}",
                q.id,
                q.revision,
                q.kind,
                inline_token(&q.text, 120)
            )
        };
        let desc = match &reply {
            InputQueueReply::Input { input, duplicate } => {
                let d = if *duplicate {
                    "\nDuplicate receipt; no second enqueue"
                } else {
                    ""
                };
                format!("{}{d}", fmt(input))
            }
            InputQueueReply::Page {
                inputs,
                next_sequence,
            } => {
                let mut s = if inputs.is_empty() {
                    "Queue empty".into()
                } else {
                    inputs.iter().map(fmt).collect::<Vec<_>>().join("\n")
                };
                if let Some(c) = next_sequence {
                    s.push_str(&format!("\nNext: /input list {c}"));
                }
                s
            }
            InputQueueReply::Modes { steer, follow_up } => {
                format!("Modes: steer {steer:?}; follow-up {follow_up:?}")
            }
        };
        state.push_message(
            MessageRole::System,
            format!("Input owner confirmed:\n{desc}"),
        );
    }
    pub fn poll(&mut self, state: &mut TuiState) -> bool {
        self.ports.retain(|p, _| state.project_index(p).is_some());
        let (vis, mut chg, mut i) = (state.active_project().to_owned(), false, 0);
        while i < self.pending.len() {
            let res = match self.pending[i].2.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    i += 1;
                    continue;
                }
                Err(_) => Err("Input owner disconnected before confirmation".into()),
            };
            let (proj, orig, _) = self.pending.remove(i);
            if let Some(idx) = state.project_index(&proj) {
                state.select_project_tab(idx);
                Self::show_result(state, res, orig);
                chg = true;
            }
        }
        if let Some(idx) = state.project_index(&vis) {
            state.select_project_tab(idx);
        }
        chg
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TuiRequestKind {
    Model,
    UserShell,
    ResourceControl,
}
pub(crate) enum TuiJobResult {
    Model(ProcessResult),
    UserShell(serde_json::Value),
    ResourceControl(serde_json::Value),
}
pub(crate) struct TuiRequest {
    pub owner: Option<Arc<Mutex<Agent>>>,
    pub text: String,
    pub kind: TuiRequestKind,
    #[cfg(feature = "remote")]
    pub remote_prompt: bool,
    #[cfg(feature = "remote")]
    pub remote_identity: Option<(crate::remote::protocol::Envelope, String)>,
    #[cfg(feature = "remote")]
    pub local_preview_project: Option<String>,
    pub execution: Option<Result<crate::worktree::subtab::SubtabExecution, String>>,
    pub provider_events: Arc<Mutex<TuiProviderEventBuffer>>,
}
impl TuiRequest {
    pub fn with_kind(
        text: String,
        kind: TuiRequestKind,
    ) -> (Self, Arc<Mutex<TuiProviderEventBuffer>>) {
        let evs = Arc::new(Mutex::new(TuiProviderEventBuffer::default()));
        let req = Self {
            owner: None,
            text,
            kind,
            #[cfg(feature = "remote")]
            remote_prompt: false,
            #[cfg(feature = "remote")]
            remote_identity: None,
            #[cfg(feature = "remote")]
            local_preview_project: None,
            execution: None,
            provider_events: Arc::clone(&evs),
        };
        (req, evs)
    }
    #[cfg(feature = "remote")]
    pub fn new(text: String) -> (Self, Arc<Mutex<TuiProviderEventBuffer>>) {
        Self::with_kind(text, TuiRequestKind::Model)
    }
    #[cfg(feature = "remote")]
    pub fn preview_local_model(&mut self, project: &str) {
        if self.kind == TuiRequestKind::Model && self.remote_identity.is_none() {
            self.local_preview_project = Some(project.to_owned());
        }
    }
}

struct PendingEntry {
    kind: TuiRequestKind,
    text: String,
    project: String,
    id: String,
    rev: u64,
}
#[derive(Default)]
pub struct TuiPendingInputs {
    items: VecDeque<PendingEntry>,
    serial: u64,
    bytes: usize,
}
impl TuiPendingInputs {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub(crate) fn front_project(&self) -> Option<String> {
        self.items.front().map(|e| e.project.clone())
    }
    #[cfg(feature = "remote")]
    pub(crate) fn projects(&self) -> impl Iterator<Item = &str> + '_ {
        self.items.iter().map(|e| e.project.as_str())
    }
    pub(crate) fn should_queue(
        &self,
        kind: TuiRequestKind,
        active: Option<TuiRequestKind>,
    ) -> bool {
        (kind != TuiRequestKind::Model && active.is_some())
            || active.is_some_and(|k| k != TuiRequestKind::Model)
            || !self.items.is_empty()
    }
    pub fn admit_prompt(&mut self, text: String, state: &mut TuiState) {
        self.admit(TuiRequestKind::Model, text, state);
    }
    pub(crate) fn admit(&mut self, kind: TuiRequestKind, text: String, state: &mut TuiState) {
        let total: usize = state.scheduled_inputs.iter().map(|e| e.text.len()).sum();
        let full = self.items.len() >= MAX_TUI_PENDING_INPUTS
            || state.scheduled_inputs.len() >= MAX_TUI_PENDING_INPUTS
            || self.bytes.saturating_add(text.len()) > MAX_TUI_PENDING_INPUT_BYTES
            || total.saturating_add(text.len()) > MAX_TUI_PENDING_INPUT_BYTES;
        if text.trim().is_empty() || full {
            state.push_message(
                MessageRole::Error,
                "Input queue full or empty input; input was not submitted",
            );
            state.set_rejected_input(text);
            return;
        }
        let id = unique_stamp("scheduled", &mut self.serial);
        let project = state.active_project().to_owned();
        self.bytes += text.len();
        self.items.push_back(PendingEntry {
            kind,
            text,
            project: project.clone(),
            id: id.clone(),
            rev: 0,
        });
        self.sync_projection(state);
        state.push_message(
            MessageRole::System,
            format!(
                "Input queued ({}) · scheduled {id} revision 0 · project {project} · /scheduled list",
                self.items.len()
            ),
        );
    }
    pub(crate) fn pop(&mut self) -> Option<(TuiRequestKind, String)> {
        let e = self.items.pop_front()?;
        self.bytes = self.bytes.saturating_sub(e.text.len());
        Some((e.kind, e.text))
    }
    pub(crate) fn sync_projection(&self, state: &mut TuiState) {
        let tabs: Vec<String> = state.project_tabs().to_vec();
        state
            .scheduled_inputs
            .retain(|e| e.interrupted && tabs.contains(&e.project));
        for e in &self.items {
            state.scheduled_inputs.push(TuiScheduledInput {
                id: e.id.clone(),
                revision: e.rev,
                project: e.project.clone(),
                kind: e.kind,
                text: e.text.clone(),
                interrupted: false,
            });
        }
        (state.workspace.checkpoint_dirty, state.dirty) = (true, true);
    }
    pub(crate) fn cancel(&mut self, state: &mut TuiState) {
        let (ap, mut n) = (state.active_project().to_owned(), 0usize);
        for i in (0..self.items.len()).rev() {
            if self.items[i].project.is_empty() || self.items[i].project == ap {
                if let Some(e) = self.items.remove(i) {
                    self.bytes = self.bytes.saturating_sub(e.text.len());
                }
                n += 1;
            }
        }
        self.sync_projection(state);
        if n > 0 {
            state.push_message(
                MessageRole::System,
                format!("Cancelled {n} queued input(s)"),
            );
        }
    }
    pub fn scheduled_command(&mut self, state: &mut TuiState, input: &str) -> bool {
        let (name, rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
        if name != "/scheduled" {
            return false;
        }
        let r = rest.trim_start();
        let (verb, tail) = r.split_once(char::is_whitespace).unwrap_or((r, ""));
        let active = state.active_project().to_owned();
        let find = |items: &VecDeque<PendingEntry>, id: &str| {
            items.iter().position(|e| e.id == id && e.project == active)
        };
        match verb {
            "" | "list" => {
                let rows: Vec<_> = state
                    .scheduled_inputs
                    .iter()
                    .filter(|e| e.project == active)
                    .collect();
                let note = if rows.iter().any(|e| e.interrupted) {
                    " (execution unconfirmed)"
                } else {
                    ""
                };
                let body = if rows.is_empty() {
                    "  (empty)".into()
                } else {
                    rows.iter()
                        .map(|e| {
                            let st = if e.interrupted {
                                "interrupted"
                            } else {
                                "queued"
                            };
                            format!(
                                "  {} rev:{} [{st}] {}",
                                e.id,
                                e.revision,
                                inline_token(&e.text, 96)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                state.push_message(MessageRole::System, format!("scheduled{note}:\n{body}"));
            }
            "cancel" => {
                let id = tail.trim();
                if let Some(p) = find(&self.items, id) {
                    if let Some(e) = self.items.remove(p) {
                        self.bytes = self.bytes.saturating_sub(e.text.len());
                    }
                    self.sync_projection(state);
                    state.push_message(
                        MessageRole::System,
                        format!("Scheduled input cancelled: {id}"),
                    );
                } else {
                    state
                        .push_message(MessageRole::Error, format!("Unknown scheduled input: {id}"));
                }
            }
            "edit" => {
                let (id, after) = tail.split_once(char::is_whitespace).unwrap_or((tail, ""));
                let (rev_s, txt) = after.trim_start().split_once(' ').unwrap_or((after, ""));
                let total: usize = state.scheduled_inputs.iter().map(|e| e.text.len()).sum();
                if let (Some(p), Some(rev)) = (find(&self.items, id), rev_s.parse::<u64>().ok())
                    && self.items[p].rev == rev
                    && !txt.trim().is_empty()
                    && total
                        .saturating_sub(self.items[p].text.len())
                        .saturating_add(txt.len())
                        <= MAX_TUI_PENDING_INPUT_BYTES
                {
                    self.bytes = self.bytes.saturating_sub(self.items[p].text.len()) + txt.len();
                    (self.items[p].text, self.items[p].rev) = (txt.to_owned(), rev + 1);
                    self.sync_projection(state);
                    state.push_message(
                        MessageRole::System,
                        format!("Scheduled input updated: {id}"),
                    );
                    return true;
                }
                state.push_message(
                    MessageRole::Error,
                    "Scheduled edit rejected; stale revision, unknown id, or budget exceeded",
                );
                state.set_rejected_input(input);
            }
            "retry" => {
                let id = tail.trim();
                if let Some(p) = state
                    .scheduled_inputs
                    .iter()
                    .position(|e| e.id == id && e.interrupted && e.project == active)
                {
                    let e = state.scheduled_inputs.remove(p);
                    self.admit(e.kind, e.text, state);
                } else {
                    state.push_message(
                        MessageRole::Error,
                        format!("Unknown interrupted scheduled input: {id}"),
                    );
                }
            }
            _ => state.push_message(
                MessageRole::Error,
                "Use /scheduled list|edit|cancel|retry ...",
            ),
        }
        true
    }
}

type NewSessionCell = Arc<Mutex<Option<Result<NewSessionCommit, AgentError>>>>;
type NewSessionReq = (Arc<Mutex<Agent>>, NewSessionPlan, NewSessionCell);
type NewSessionWorker =
    BackgroundRunner<NewSessionReq, (), (), fn(NewSessionReq, CancellationToken) -> Result<(), ()>>;
pub(crate) struct ActiveNewSession {
    id: JobId,
    project: String,
    owner: Arc<Mutex<Agent>>,
    text: String,
    cell: NewSessionCell,
}
pub(crate) struct NewSessionControl {
    pub worker: NewSessionWorker,
    pub active: Option<ActiveNewSession>,
}
impl NewSessionControl {
    fn run((owner, plan, cell): NewSessionReq, tok: CancellationToken) -> Result<(), ()> {
        let dl = Instant::now() + Duration::from_millis(100);
        let mut res = loop {
            if tok.is_cancelled() {
                break Err(AgentError::Backend(crate::backend::BackendError::Cancelled));
            }
            match owner.try_lock() {
                Ok(mut ag) => break plan.execute(&mut ag, &|| tok.is_cancelled()),
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < dl => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break Err(AgentError::InvalidTurn("new session owner is busy".into())),
            }
        };
        if res.is_ok() {
            tok.mark_completed();
        }
        if tok.is_cancelled() {
            res = Err(AgentError::Backend(crate::backend::BackendError::Cancelled));
        }
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
        Ok(())
    }
    pub fn new() -> Self {
        let cfg = RuntimeConfig {
            max_pending: 0,
            ..Default::default()
        };
        Self {
            worker: BackgroundRunner::spawn(
                Self::run as fn(NewSessionReq, CancellationToken) -> Result<(), ()>,
                cfg,
            ),
            active: None,
        }
    }
    pub fn owns(&self, project: &str) -> bool {
        self.active.as_ref().is_some_and(|a| a.project == project)
    }
    pub fn start(
        &mut self,
        state: &mut TuiState,
        owner: Arc<Mutex<Agent>>,
        plan: NewSessionPlan,
        text: &str,
    ) -> Result<(), String> {
        if self.active.is_some() {
            return Err("another new session is being prepared".into());
        }
        let cell = Arc::new(Mutex::new(None));
        let id = self
            .worker
            .try_submit((Arc::clone(&owner), plan, Arc::clone(&cell)))
            .map_err(err_s)?;
        self.active = Some(ActiveNewSession {
            id,
            project: state.active_project().to_owned(),
            owner,
            text: text.to_owned(),
            cell,
        });
        state.set_busy(true);
        state.set_status("Preparing new session");
        Ok(())
    }
    pub fn cancel_current(&self, state: &mut TuiState) -> bool {
        let Some(act) = self
            .active
            .as_ref()
            .filter(|a| a.project == state.active_project())
        else {
            return false;
        };
        let _ = self.worker.try_cancel(act.id);
        state.set_status("Interrupt requested");
        true
    }
    pub fn poll(
        &mut self,
        state: &mut TuiState,
        host: &mut ProjectRuntimeHost,
        inputs: &mut TuiInputControls,
    ) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.worker.try_next_event() {
            let (id, out) = match ev {
                RuntimeEvent::Completed { id, outcome } => (id, outcome),
                RuntimeEvent::Rejected { id, .. } => (id, JobOutcome::Failed(())),
                _ => continue,
            };
            if self.active.as_ref().is_none_or(|a| a.id != id) {
                continue;
            }
            let act = self.active.take().unwrap();
            let result = act.cell.lock().unwrap_or_else(|e| e.into_inner()).take();
            let vis = state.active_project().to_owned();
            if let Some(Ok(ref c)) = result {
                host.pool.accept_new_session(c);
            }
            if let Some(idx) = state.project_index(&act.project) {
                state.select_project_tab(idx);
                state.set_busy(false);
                drain_agent_tool_events(&act.owner, state);
                match (result, out) {
                    (Some(Ok(_)), _) => {
                        if let Ok(ag) = act.owner.try_lock() {
                            sync_active_owner(state, &act.project, &ag, true);
                            inputs.remember_owner(&act.project, &ag);
                        }
                        state.set_status("New session ready");
                    }
                    (Some(Err(err)), _) => {
                        let msg = err.to_string();
                        let (pend, att) = if msg.contains("pending input") {
                            crate::tui::loop_ops::inspect_pending_for_new_session(&act.owner)
                        } else {
                            (Vec::new(), 0)
                        };
                        if !pend.is_empty() || att > 0 {
                            state.offer_new_session_choice_with_attachments(act.project, pend, att);
                            state.set_status("New session needs a decision");
                        } else {
                            state.set_rejected_input(act.text);
                            state.push_message(MessageRole::Error, msg);
                            state.set_status("Request failed");
                        }
                    }
                    _ => {
                        state.set_rejected_input(act.text);
                        state.set_status("Interrupted");
                    }
                }
            }
            if let Some(idx) = state.project_index(&vis) {
                state.select_project_tab(idx);
            }
            changed = true;
        }
        changed
    }
    pub fn shutdown(self) {
        let _ = self.worker.shutdown_and_join();
    }
}

#[derive(Debug)]
pub(crate) enum TuiStreamEvent {
    Provider(ProviderEvent),
    Agent(AgentEvent),
}
#[derive(Debug, Default)]
pub(crate) struct TuiProviderEventBuffer {
    events: VecDeque<TuiStreamEvent>,
    bytes: usize,
    dropped: u64,
}
impl TuiProviderEventBuffer {
    pub fn push(&mut self, ev: ProviderEvent, limit: usize) {
        let b = serialized_event_bytes(&ev);
        self.push_inner(TuiStreamEvent::Provider(ev), b, limit);
    }
    pub fn push_agent(&mut self, ev: AgentEvent) {
        let b = serialized_event_bytes(&ev);
        self.push_inner(TuiStreamEvent::Agent(ev), b, MAX_TUI_PROVIDER_EVENTS);
    }
    fn push_inner(&mut self, ev: TuiStreamEvent, b: usize, max_ev: usize) {
        if max_ev > 0
            && self.events.len() < max_ev
            && self.bytes.saturating_add(b) <= MAX_TUI_PROVIDER_BYTES
        {
            self.bytes += b;
            self.events.push_back(ev);
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }
    pub fn take(&mut self) -> (VecDeque<TuiStreamEvent>, u64) {
        self.bytes = 0;
        (
            std::mem::take(&mut self.events),
            std::mem::take(&mut self.dropped),
        )
    }
}
fn serialized_event_bytes(event: &impl Serialize) -> usize {
    struct C(usize);
    impl io::Write for C {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(b.len());
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut c = C(0);
    serde_json::to_writer(&mut c, event).map_or(usize::MAX, |()| c.0)
}

pub(crate) fn drain_agent_tool_events(shared: &Arc<Mutex<Agent>>, state: &mut TuiState) {
    let Ok(mut ag) = shared.try_lock() else {
        return;
    };
    for ev in ag.take_events() {
        match ev {
            AgentEvent::ToolCall { call_id, tool, .. } => state.tool_call_started(call_id, tool),
            AgentEvent::ToolResult {
                call_id, success, ..
            } => {
                let st = if success {
                    ToolRunStatus::Succeeded
                } else {
                    ToolRunStatus::Failed
                };
                state.tool_call_finished(call_id, st);
            }
            _ => {}
        }
    }
    let req = InputQueueRequest {
        schema_version: PROTOCOL_VERSION,
        id: "tui-refresh-inputs".into(),
        kind: "input_queue".into(),
        session_id: ag.session().session_id().to_owned(),
        input_queue: InputQueueAction::List {
            after_sequence: None,
            limit: 32,
        },
    };
    if let Ok(reply) = ag.input_queue_request(req) {
        state.update_input_queue(&reply);
    }
    state.refresh_session_snapshot(ag.session());
    state.refresh_transcript_status(&ag);
}

pub(crate) fn drain_tui_provider_events(
    state: &mut TuiState,
    job_id: u64,
    events: &Arc<Mutex<TuiProviderEventBuffer>>,
) -> bool {
    let Ok(mut buf) = events.lock() else {
        return false;
    };
    let ((evs, dropped), mut chg, mut seq, turn) =
        (buf.take(), false, 0u64, format!("job-{job_id}"));
    for ev in evs {
        chg = true;
        match ev {
            TuiStreamEvent::Agent(e) => {
                if let Ok(v) = ViewEvent::from_agent_event(seq, None, &e) {
                    seq += 1;
                    state.apply_view_event_for_job(job_id, &v);
                }
            }
            TuiStreamEvent::Provider(e) if !matches!(e, ProviderEvent::Completed { .. }) => {
                if let Ok(v) = ViewEvent::from_provider_event(seq, None, Some(&turn), None, &e) {
                    seq += 1;
                    state.apply_view_event_for_job(job_id, &v);
                }
                if let ProviderEvent::Warning { message } = e {
                    state.push_message(MessageRole::System, message);
                }
            }
            TuiStreamEvent::Provider(_) => {}
        }
    }
    if dropped > 0 {
        state.push_message(
            MessageRole::Error,
            format!("Provider stream truncated: {dropped} event(s) dropped; final response remains authoritative"),
        );
        chg = true;
    }
    chg
}

pub(crate) fn reload_state_from_agent(state: &mut TuiState, agent: &Agent) {
    let turns = match agent.selected_history() {
        Ok(t) => t,
        Err(err) => {
            state.push_message(MessageRole::Error, err.to_string());
            return;
        }
    };
    state.clear_messages();
    for t in &turns {
        let role = match t.role {
            TurnRole::User => MessageRole::User,
            TurnRole::Assistant => MessageRole::Assistant,
            TurnRole::Tool => MessageRole::Tool,
            TurnRole::System => MessageRole::System,
        };
        for r in turn_reasoning(t) {
            state.push_message(MessageRole::Reasoning, r);
        }
        state.push_message(role, &t.content);
    }
    state.refresh_session_snapshot(agent.session());
}

pub(crate) fn finish_turn_reasoning(state: &mut TuiState, job: u64, turn: &Turn) {
    let text = turn_reasoning(turn).join("\n");
    if text.is_empty() {
        return;
    }
    if state.reasoning_job_id == Some(job) {
        if state.transcript.finalize_last_of_role(
            crate::tui::transcript::TranscriptRole::Reasoning,
            bound_text(text),
        ) {
            state.dirty = true;
        }
    } else {
        state.push_message(MessageRole::Reasoning, text);
        state.reasoning_job_id = Some(job);
    }
}

fn turn_reasoning(turn: &Turn) -> Vec<&str> {
    turn.metadata
        .as_ref()
        .and_then(|m| m.get("annotations"))
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter(|a| a["type"].as_str() == Some("reasoning"))
        .filter_map(|a| a["text"].as_str())
        .collect()
}
