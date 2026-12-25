//! Per-project runtime owner pool adapter, atomic B1/B2 recovery, and owner
//! synchronization (`ZPT-013`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
#[cfg(feature = "remote")]
use std::time::Instant;

use crate::approval::{ApprovalMode, ApprovalPolicy};
use crate::core::{Agent, AgentError, AgentPhase};
use crate::project_workspace::{ProjectOwnerPool, ProjectWorkspace};
use crate::session::SessionStore;
use crate::slash::SessionAction;
#[cfg(feature = "remote")]
use crate::slash::{self, SlashCommand};
use crate::tui::app::{MessageRole, TuiState};
use crate::tui::workspace::{ProjectIntent, ProjectTabMetadata};
use crate::worktree::subtab::{LegacySubtab, SubtabKind, SubtabState};

pub(crate) use crate::tui::jobs::{
    NewSessionControl, TuiJobResult, TuiProviderEventBuffer, TuiRequest, TuiRequestKind,
    drain_agent_tool_events, drain_tui_provider_events, finish_turn_reasoning,
    reload_state_from_agent,
};
pub use crate::tui::jobs::{TuiInputControls, TuiPendingInputs};

fn err_s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub struct ProjectRuntimeHost {
    pub(crate) pool: ProjectOwnerPool,
    #[cfg(feature = "remote")]
    pub(crate) worktrees: crate::worktree::worktree_host::WorktreeHost,
}

impl ProjectRuntimeHost {
    pub fn new(state: &mut TuiState, agent: Arc<Mutex<Agent>>) -> Result<Self, String> {
        let owner = agent.lock().map_err(|_| "agent lock poisoned")?;
        state.initialize_project_workspace(&owner)?;
        let cwd = owner
            .attachment_workspace_root()
            .unwrap_or_else(|| Path::new(&owner.session().header().cwd))
            .to_path_buf();
        let actual = ProjectWorkspace::default()
            .with_directory(Some(&cwd), &cwd)
            .map_err(err_s)?
            .0;
        let aid = actual.active().unwrap().id().as_str().to_owned();
        let (wanted, meta) = (
            state.active_project().to_owned(),
            ProjectTabMetadata::from_session(owner.session()),
        );
        drop(owner);
        let mut host = Self {
            pool: ProjectOwnerPool::new(Arc::clone(&agent))?,
            #[cfg(feature = "remote")]
            worktrees: crate::worktree::worktree_host::WorktreeHost::default(),
        };
        state.set_auto_approve(host.pool.auto_approve());
        if state.project_index(&aid).is_none() {
            let cur = state.workspace.project_workspace.as_ref().unwrap();
            let ws = cur.with_directory(Some(&cwd), &cwd).map_err(err_s)?.0;
            state.workspace.project_workspace = Some(ws);
            state.open_project_tab(aid.clone());
        }
        state.workspace.project_metadata.insert(aid.clone(), meta);
        if wanted != aid {
            let idx = state.project_index(&wanted).unwrap();
            if let Err(err) = host.apply(state, ProjectIntent::Select(idx)) {
                state.select_project_tab(state.project_index(&aid).unwrap());
                let w = state.workspace.project_workspace.as_ref().unwrap();
                let tid = w
                    .tabs()
                    .iter()
                    .find(|t| t.id().as_str() == aid)
                    .unwrap()
                    .id();
                state.workspace.project_workspace = Some(w.with_active(tid).map_err(err_s)?);
                state.push_message(
                    MessageRole::Error,
                    format!("Saved project could not be restored: {err}"),
                );
            }
        }
        let saved = saved_session_paths(state);
        let ws = state
            .workspace
            .project_workspace
            .clone()
            .ok_or("missing project workspace")?;
        host.pool.publish(ws, &saved)?;
        Ok(host)
    }

    pub fn restore_shared_workspace(&mut self, state: &mut TuiState) -> Result<(), String> {
        if self.pool.restore_checkpoint()? {
            let (prev, ws) = (saved_session_paths(state), self.pool.workspace().clone());
            let wanted = ws
                .active()
                .ok_or("no saved active project")?
                .id()
                .as_str()
                .to_owned();
            reconcile_workspace_tabs(state, &ws, self.pool.sessions());
            let idx = state
                .project_index(&wanted)
                .ok_or("missing restored project")?;
            state.select_project_tab(idx);
            state.workspace.project_workspace = Some(ws);
            if let Ok(ag) = self.pool.active().lock() {
                sync_state_from_owner(state, &ag, &prev);
            }
        } else {
            self.pool
                .publish(self.pool.workspace().clone(), &Default::default())?;
        }
        for tab in self.pool.workspace().tabs().to_vec() {
            let id = tab.id().as_str();
            if !self.pool.has_subtab_state(id) {
                let leg: Vec<_> = state
                    .workspace
                    .subtabs_for(id)
                    .into_iter()
                    .map(|t| LegacySubtab {
                        name: t.name,
                        root: t.root,
                        concurrency: t.concurrency,
                        kind: SubtabKind::from(&t.kind),
                    })
                    .collect();
                let act = state.workspace.active_subtab_index(id);
                self.pool.migrate_legacy_subtabs(id, &leg, act)?;
            }
            self.restore_subtab_view(state, id)?;
        }
        state.workspace.checkpoint_dirty = true;
        state.sync_synergy_chrome();
        Ok(())
    }

    /// Atomic B1/B2 recovery on deleted saved workspace: fall back to live `cwd`,
    /// reopen writable `SessionStore`, rebind builtin tools, and emit a visible notice.
    pub fn recover_missing_workspace(
        &mut self,
        state: &mut TuiState,
        reason: &str,
    ) -> Result<(), String> {
        let cwd = std::env::current_dir()
            .and_then(|p| p.canonicalize())
            .map_err(err_s)?;
        let ws = ProjectWorkspace::default()
            .with_directory(Some(&cwd), &cwd)
            .map_err(err_s)?
            .0;
        let id = ws
            .active()
            .ok_or("no active fallback project")?
            .id()
            .as_str()
            .to_owned();
        let owner = self.pool.active();
        let mut sessions = BTreeMap::new();
        {
            let mut ag = owner
                .lock()
                .map_err(|_| "agent lock poisoned during recovery")?;
            let cur = Path::new(&ag.session().header().cwd).canonicalize().ok();
            let same = cur.as_deref() == Some(cwd.as_path());
            if same {
                let p = ag.session().path().to_path_buf();
                ag.resume_session(p)
                    .map_err(|e| format!("reopen fallback session: {e}"))?;
            }
            let troot = ag
                .attachment_workspace_root()
                .and_then(|p| p.canonicalize().ok());
            if troot.as_deref() != Some(cwd.as_path()) {
                let mode = if self.pool.auto_approve() {
                    ApprovalMode::Never
                } else {
                    ApprovalMode::ReadOnly
                };
                let pol = ag.configured_approval_policy().unwrap_or(ApprovalPolicy {
                    mode,
                    ..Default::default()
                });
                let reg = crate::tools::ToolRegistry::with_default_builtins().map_err(err_s)?;
                let ctx = crate::tools::ToolContext::new(&cwd).map_err(err_s)?;
                ag.set_tools(reg, ctx, crate::tools::SideEffectPolicy::all_builtins());
                let _ = ag.set_approval_policy(pol);
            }
            if same {
                sessions.insert(id.clone(), ag.session().path().to_path_buf());
                self.pool.refresh_owner_context(&id, &ag);
                self.pool.refresh_owner_control(&id, &ag);
            }
        }
        self.pool.publish(ws.clone(), &sessions)?;
        reconcile_workspace_tabs(state, &ws, self.pool.sessions());
        if let Some(i) = state.project_index(&id) {
            state.select_project_tab(i);
        }
        state.workspace.project_workspace = Some(ws);
        if let Ok(ag) = self.pool.active().lock() {
            sync_active_owner(state, &id, &ag, false);
        }
        let _ = self.restore_subtab_view(state, &id);
        state.workspace.checkpoint_dirty = true;
        state.sync_synergy_chrome();
        state.push_message(
            MessageRole::System,
            format!(
                "Saved workspace unavailable ({reason}); started cleanly in {}",
                cwd.display()
            ),
        );
        state.set_status(format!("Started in {}", cwd.display()));
        Ok(())
    }

    pub(crate) fn restore_subtab_view(
        &self,
        state: &mut TuiState,
        project: &str,
    ) -> Result<(), String> {
        state
            .workspace
            .set_host_subtabs(project, self.pool.subtab_state(project)?);
        state.sync_synergy_chrome();
        Ok(())
    }
    pub fn sync_subtab_view(&mut self, state: &mut TuiState) -> Result<(), String> {
        for tab in self.pool.workspace().tabs().to_vec() {
            let id = tab.id().as_str();
            let before = self.pool.subtab_state(id)?;
            let Some(mut next) = state.workspace.host_subtabs.get(id).cloned() else {
                continue;
            };
            if next == before {
                continue;
            }
            next.revision = before
                .revision
                .checked_add(1)
                .ok_or("subtab revision exhausted")?;
            if let Err(err) = self.pool.commit_subtabs(id, before.revision, next) {
                self.restore_subtab_view(state, id)?;
                return Err(err);
            }
            self.restore_subtab_view(state, id)?;
        }
        Ok(())
    }
    pub fn host_subtab_state(&self, project: &str) -> Result<SubtabState, String> {
        self.pool.subtab_state(project)
    }
    pub fn active(&self, state: &TuiState) -> Arc<Mutex<Agent>> {
        self.pool
            .owner(state.active_project())
            .expect("committed project owner")
    }

    #[cfg(feature = "remote")]
    pub fn remote_workspace_identity(&self) -> (&str, u64) {
        (self.pool.workspace_owner(), self.pool.workspace_revision())
    }
    #[cfg(feature = "remote")]
    pub fn poll_remote_workers(&mut self) {
        self.worktrees.poll(&mut self.pool);
    }
    #[cfg(feature = "remote")]
    pub fn remote_workers_busy(&self, project: &str) -> bool {
        self.worktrees.busy(project)
    }
    #[cfg(not(feature = "remote"))]
    pub fn remote_workers_busy(&self, _project: &str) -> bool {
        false
    }
    #[cfg(feature = "remote")]
    pub fn shutdown_remote_workers(&mut self, deadline: Instant) {
        std::mem::take(&mut self.worktrees).shutdown(&self.pool, deadline);
    }
    #[cfg(feature = "remote")]
    fn selected_host_subtab(&self, state: &TuiState) -> Result<String, ()> {
        let tabs = self
            .pool
            .subtab_state(state.active_project())
            .map_err(|_| ())?;
        let sel = state
            .subtabs()
            .get(state.active_subtab())
            .cloned()
            .ok_or(())?;
        let act = tabs
            .tabs
            .iter()
            .find(|t| t.id == tabs.active_id)
            .ok_or(())?;
        let ok = Path::new(&sel.root) == act.root
            && SubtabKind::from(&sel.kind) == act.kind
            && sel.name == act.name;
        ok.then_some(tabs.active_id).ok_or(())
    }
    #[cfg(feature = "remote")]
    pub fn dispatch_local_worktree_status(&self, state: &mut TuiState, input: &str) -> bool {
        if !matches!(slash::parse(input), Ok(Some(SlashCommand::Status))) {
            return false;
        }
        let p = state.active_project();
        let res = self.selected_host_subtab(state).and_then(|t| {
            self.worktrees
                .local_status(&self.pool, p, &t)
                .map_err(|_| ())
        });
        match res {
            Ok(tasks) if tasks.is_empty() => return false,
            Ok(tasks) => {
                let mut lines = vec![format!("Worktree tasks ({}):", tasks.len())];
                for t in tasks {
                    let ph = serde_json::to_value(t.state)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned));
                    let sfx = if t.runtime_active {
                        " (runtime active)"
                    } else {
                        ""
                    };
                    let req = crate::security::redact_text(&t.request, &[]);
                    lines.push(format!(
                        "{} / {req}: {}{sfx}",
                        t.device,
                        ph.as_deref().unwrap_or("unknown_outcome")
                    ));
                }
                state.push_message(MessageRole::System, lines.join("\n"));
                state.set_status("Worktree status inspected");
            }
            Err(_) => state.set_status("Worktree status unavailable; no task outcome inferred"),
        }
        true
    }
    #[cfg(feature = "remote")]
    pub fn cancel_active_worktree_tasks(&mut self, state: &mut TuiState) -> bool {
        let p = state.active_project().to_owned();
        if !self.worktrees.busy(&p) {
            return false;
        }
        let res = self.selected_host_subtab(state).and_then(|t| {
            self.worktrees
                .cancel_local(&self.pool, &p, &t)
                .map_err(|_| ())
        });
        match res {
            Ok(r) if r.requested == 0 && r.deferred == 0 => return false,
            Ok(r) => state.set_status(format!(
                "Worktree interrupt requested for {} task(s); {} not admitted; waiting for task exit",
                r.requested, r.deferred
            )),
            Err(_) => state.set_status("Worktree interrupt unavailable; task ownership retained"),
        }
        true
    }
    #[cfg(feature = "remote")]
    pub fn dispatch_local_worktree_cancel(&mut self, state: &mut TuiState, input: &str) -> bool {
        if !self.remote_workers_busy(state.active_project())
            || !matches!(slash::parse(input), Ok(Some(SlashCommand::Cancel)))
        {
            return false;
        }
        state.push_message(MessageRole::User, input);
        if !self.cancel_active_worktree_tasks(state) {
            state.set_status("No running worktree task in the selected tab");
        }
        true
    }
    #[cfg(feature = "remote")]
    pub(crate) fn cancel_remote_worker(
        &mut self,
        reg: &crate::remote::auth::DeviceRegistry,
        dev: &crate::remote::auth::AuthenticatedDevice,
        req: &crate::remote::protocol::Envelope,
    ) -> Option<crate::remote::protocol::Envelope> {
        self.worktrees.cancel(&mut self.pool, reg, dev, req)
    }
    #[cfg(feature = "remote")]
    pub fn dispatch_remote(
        &mut self,
        state: &mut TuiState,
        reg: &crate::remote::auth::DeviceRegistry,
        dev: &crate::remote::auth::AuthenticatedDevice,
        req: crate::remote::protocol::Envelope,
        admitted: &std::collections::BTreeSet<String>,
    ) -> crate::remote::protocol::Envelope {
        crate::tui::remote::dispatch_remote_request(self, state, reg, dev, req, admitted)
    }

    pub fn resume_session(
        &mut self,
        state: &mut TuiState,
        action: &SessionAction,
    ) -> Result<serde_json::Value, String> {
        if state.is_busy() {
            return Err("session cannot be opened while the project is busy".into());
        }
        let id = state.active_project().to_owned();
        let owner = self.pool.owner(&id).ok_or("project not found")?;
        let mut ag = owner
            .try_lock()
            .map_err(|_| "session cannot be opened while the agent is busy")?;
        let commit = |s: &SessionStore| {
            self.pool
                .commit_resumed_session(&id, s)
                .map_err(AgentError::InvalidTurn)
        };
        let data = match action {
            SessionAction::Open { path } => {
                crate::headless::open_session_path_with_commit(&mut ag, path, commit)?
            }
            SessionAction::ResumeLast => {
                crate::headless::resume_last_session_view_with_commit(&mut ag, commit)?
            }
            _ => return Err("expected session open or resume-last".into()),
        };
        self.pool.refresh_owner_control(&id, &ag);
        sync_active_owner(state, &id, &ag, true);
        Ok(data)
    }

    pub fn apply(&mut self, state: &mut TuiState, intent: ProjectIntent) -> Result<(), String> {
        let cur = state
            .workspace
            .project_workspace
            .as_ref()
            .ok_or("project host is not initialized")?;
        let base = cur.active().ok_or("no active project")?.cwd();
        let find = |k: &str| {
            cur.tabs()
                .iter()
                .find(|t| t.id().as_str() == k)
                .ok_or("project not found")
        };
        let ws = match &intent {
            ProjectIntent::Open(p) => cur.with_directory(Some(p), base).map_err(err_s)?.0,
            ProjectIntent::Select(i) => {
                let k = state.project_tabs().get(*i).ok_or("project not found")?;
                cur.with_active(find(k)?.id()).map_err(err_s)?
            }
            ProjectIntent::Close(k) => {
                if let Some(o) = self.pool.owner(k) {
                    let g = o
                        .try_lock()
                        .map_err(|_| "Project is running; wait or cancel before closing.")?;
                    if g.phase() == AgentPhase::Running {
                        return Err("Project is running".into());
                    }
                }
                cur.without_project(find(k)?.id()).map_err(err_s)?
            }
        };
        let id = ws
            .active()
            .ok_or("no active project")?
            .id()
            .as_str()
            .to_owned();
        let saved = saved_session_paths(state);
        self.pool.publish(ws.clone(), &saved)?;
        if let Ok(ag) = self.pool.active().try_lock() {
            state
                .workspace
                .project_metadata
                .insert(id.clone(), ProjectTabMetadata::from_session(ag.session()));
        }
        if let Some(i) = state.project_index(&id) {
            state.select_project_tab(i);
        } else {
            state.open_project_tab(id);
        }
        if let ProjectIntent::Close(k) = &intent {
            state.close_project_tab(k);
        }
        state.workspace.project_workspace = Some(ws);
        state.workspace.checkpoint_dirty = true;
        if let Ok(ag) = self.active(state).try_lock() {
            sync_state_from_owner(state, &ag, &saved);
        }
        state.sync_synergy_chrome();
        Ok(())
    }
}

#[cfg(feature = "remote")]
impl Drop for ProjectRuntimeHost {
    fn drop(&mut self) {
        self.shutdown_remote_workers(Instant::now() + crate::runtime::DEFAULT_SHUTDOWN_GRACE);
    }
}

pub(crate) fn sync_active_owner(
    state: &mut TuiState,
    project: &str,
    ag: &Agent,
    preserve_approval: bool,
) {
    let mut m = ProjectTabMetadata::from_session(ag.session());
    if preserve_approval {
        m.approval_mode = state
            .project_metadata(project)
            .map(|x| x.approval_mode)
            .unwrap_or_default();
    }
    state.set_active_project_metadata(m);
    reload_state_from_agent(state, ag);
    state.refresh_transcript_status(ag);
}

fn sync_state_from_owner(state: &mut TuiState, ag: &Agent, prev: &BTreeMap<String, PathBuf>) {
    let ap = state.active_project();
    let chg = match state.project_session_cursor(ap) {
        Some((sid, _)) => sid != ag.session().session_id(),
        None => prev
            .get(ap)
            .is_some_and(|p| p.as_path() != ag.session().path()),
    };
    state.set_active_project_metadata(ProjectTabMetadata::from_session(ag.session()));
    state.refresh_session_snapshot(ag.session());
    state.refresh_transcript_status(ag);
    if chg || state.message_count() == 0 {
        reload_state_from_agent(state, ag);
    }
}

fn saved_session_paths(state: &TuiState) -> BTreeMap<String, PathBuf> {
    state
        .workspace
        .project_metadata
        .iter()
        .filter_map(|(id, m)| {
            m.session_path
                .as_ref()
                .map(|p| (id.clone(), PathBuf::from(p)))
        })
        .collect()
}

pub(crate) fn reconcile_workspace_tabs(
    state: &mut TuiState,
    ws: &ProjectWorkspace,
    sessions: &BTreeMap<String, PathBuf>,
) {
    for tab in ws.tabs() {
        let id = tab.id().as_str().to_owned();
        if state.project_index(&id).is_none() {
            state.open_project_tab(id.clone());
        }
        let m = state
            .workspace
            .project_metadata
            .entry(id.clone())
            .or_default();
        m.cwd = tab.cwd().display().to_string();
        m.session_path = sessions.get(&id).map(|p| p.display().to_string());
    }
    for id in state.project_tabs().to_vec() {
        if !ws.tabs().iter().any(|t| t.id().as_str() == id) {
            state.close_project_tab(&id);
        }
    }
}

pub(crate) fn bind_agent_to_active_project(state: &mut TuiState, agent: &mut Agent) {
    let meta = state
        .project_metadata(state.active_project())
        .cloned()
        .unwrap_or_default();
    if let Some(p) = meta.session_path.as_deref()
        && let Err(err) = agent.resume_session(p.to_owned())
    {
        state.push_message(
            MessageRole::Error,
            format!("project session switch failed: {err}"),
        );
    }
    if !meta.cwd.trim().is_empty()
        && let Ok(ctx) = crate::tools::ToolContext::new(&meta.cwd)
    {
        agent.set_attachment_workspace(ctx);
    }
    let mode = if state.auto_approve() {
        ApprovalMode::Never
    } else {
        meta.approval_mode
    };
    agent.set_approval_policy(ApprovalPolicy {
        mode,
        ..Default::default()
    });
    state.refresh_session_snapshot(agent.session());
}
