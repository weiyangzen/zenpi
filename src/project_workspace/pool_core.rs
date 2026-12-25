//! Core `ProjectOwnerPool` lifecycle: creation, session plans, checkpoint restore, and publishing.

use std::path::{Path, PathBuf};

use serde::Deserialize;
#[cfg(feature = "remote")]
use sha2::{Digest, Sha256};

use super::checkpoint::{
    OwnerCheckpoint, REMOTE_STATE_FILE, core_checkpoint, read_owner_checkpoint,
};
#[cfg(feature = "remote")]
use super::remote_state::{RemoteWorkspaceState, WorkspaceReceipt};
use super::{
    NewSessionCommit, NewSessionPlan, OpenOutcome, OwnerControl, ProjectContext, ProjectOwnerPool,
    ProjectWorkspace, validate_path_text,
};

impl ProjectOwnerPool {
    pub fn new(
        agent: std::sync::Arc<std::sync::Mutex<crate::core::Agent>>,
    ) -> Result<Self, String> {
        let owner = agent.lock().map_err(|_| "project owner lock poisoned")?;
        let cwd = owner
            .attachment_workspace_root()
            .unwrap_or_else(|| Path::new(&owner.session().header().cwd));
        let workspace = ProjectWorkspace::default()
            .with_directory(Some(cwd), cwd)
            .map_err(|e| e.to_string())?
            .0;
        let id = workspace
            .active()
            .ok_or("missing initial project")?
            .id()
            .as_str()
            .to_owned();
        let session = owner.session().path().to_path_buf();
        let session = if session.is_absolute() {
            session
        } else {
            std::env::current_dir()
                .map_err(|e| e.to_string())?
                .join(session)
        };
        // An explicit value, never inferred from the approval mode: an owner
        // that happens not to prompt is not the same fact as a user asking for
        // a blanket allow, and only the second may spread to other owners.
        let auto_approve = owner.auto_approve();
        let control = OwnerControl {
            project: id.clone(),
            input_port: owner.input_port(),
            approval: owner.approval_coordinator(),
        };
        let mut owner_nonce = [0; 32];
        getrandom::getrandom(&mut owner_nonce).map_err(|e| e.to_string())?;
        Ok(Self {
            workspace,
            owners: [(id.clone(), std::sync::Arc::clone(&agent))].into(),
            initial_session: (id.clone(), session.clone()),
            contexts: [(id.clone(), ProjectContext::from_agent(&id, &owner))].into(),
            control: [(id.clone(), control)].into(),
            checkpoint: None,
            revision: 0,
            #[cfg(feature = "remote")]
            remote_workspace: RemoteWorkspaceState::default(),
            #[cfg(feature = "remote")]
            remote_owner: format!("{:x}", Sha256::digest(owner_nonce)),
            #[cfg(feature = "remote")]
            pending_remote_receipt: None,
            subtabs: Default::default(),
            #[cfg(feature = "remote")]
            worker_owners: Default::default(),
            sessions: [(id, session.clone())].into(),
            overrides: owner.project_overrides(),
            echo_fixture: owner.backend_name() == "echo",
            auto_approve,
            session_root: session
                .parent()
                .ok_or("session has no parent")?
                .join("projects"),
        })
    }
    /// True when every owner prepared by this pool auto-approves (ZS1-180).
    pub fn auto_approve(&self) -> bool {
        self.auto_approve
    }

    pub fn context(&self, id: &str) -> Option<&ProjectContext> {
        self.contexts.get(id)
    }
    pub fn active_context(&self) -> &ProjectContext {
        self.context(
            self.workspace
                .active()
                .expect("committed project")
                .id()
                .as_str(),
        )
        .expect("prepared context")
    }
    pub fn refresh_owner_context(&mut self, id: &str, agent: &crate::core::Agent) {
        self.contexts
            .insert(id.to_owned(), ProjectContext::from_agent(id, agent));
        let session_path = agent.session().path();
        let session_path = session_path.canonicalize().unwrap_or_else(|_| {
            if session_path.is_absolute() {
                session_path.to_path_buf()
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(session_path))
                    .unwrap_or_else(|_| session_path.to_path_buf())
            }
        });
        self.sessions.insert(id.to_owned(), session_path);
    }
    /// A worker owns only a checkpoint proposal, never another Agent. The
    /// existing compare-and-replace writer rejects concurrent host changes.
    pub(crate) fn new_session_plan(
        &self,
        id: &str,
        request_id: Option<String>,
        fingerprint: String,
        version: u16,
    ) -> Result<NewSessionPlan, String> {
        #[cfg(feature = "remote")]
        if !self.worker_handles(id).is_empty() {
            return Err("retire project worker owners before replacing its master session".into());
        }
        let checkpoint = self
            .checkpoint
            .clone()
            .ok_or("new session requires a durable project owner checkpoint")?;
        Ok(NewSessionPlan {
            remote_identity: None,
            context: self.contexts.get(id).ok_or("project not found")?.clone(),
            old_path: self
                .sessions
                .get(id)
                .ok_or("project session not found")?
                .clone(),
            workspace: self.workspace.clone(),
            sessions: self.sessions.clone(),
            checkpoint,
            revision: self.revision,
            request_id,
            fingerprint,
            version,
            #[cfg(feature = "remote")]
            remote_workspace: self.remote_workspace.clone(),
            subtabs: self.subtabs.clone(),
        })
    }

    pub(crate) fn accept_new_session(&mut self, committed: &NewSessionCommit) {
        if let Some(control) = &committed.control {
            self.control
                .insert(committed.context.project_id.clone(), control.clone());
        }
        #[cfg(feature = "remote")]
        let previous_session = self
            .contexts
            .get(&committed.context.project_id)
            .map(|context| context.session_id.clone());
        #[cfg(feature = "remote")]
        {
            self.remote_workspace = committed.remote_workspace.clone();
        }
        self.revision = committed.revision;
        self.contexts.insert(
            committed.context.project_id.clone(),
            committed.context.clone(),
        );
        self.sessions
            .insert(committed.context.project_id.clone(), committed.path.clone());
        if let Some(checkpoint) = &mut self.checkpoint {
            *checkpoint = committed.checkpoint.clone();
        }
        #[cfg(feature = "remote")]
        if let Some(session) = previous_session {
            crate::remote::wakeup::notify(&session);
        }
        self.notify_workspace_sessions();
    }

    #[cfg(feature = "remote")]
    /// Reserve a remote identity before the existing replacement transaction.
    pub(crate) fn remote_new_session_plan(
        &mut self,
        id: &str,
        device: &str,
        request: &str,
        fingerprint: &str,
    ) -> Result<NewSessionPlan, String> {
        let _ = self.new_session_plan(id, Some(request.into()), fingerprint.into(), 1)?;
        if self
            .workspace_receipt(device, request, fingerprint)
            .map_err(|_| "new session identity unavailable")?
            .is_some()
        {
            return Err("new session identity already reserved".into());
        }
        let mut remote = self.remote_workspace.clone();
        remote.receipts.push(WorkspaceReceipt {
            device_id: device.into(),
            request_id: request.into(),
            fingerprint: fingerprint.into(),
            result: serde_json::Value::Null,
            worktree_intent: None,
            quota_intent: None,
        });
        let bytes = self.core_bytes()?;
        self.checkpoint
            .as_mut()
            .ok_or("missing new session checkpoint")?
            .commit(&bytes, Some(&remote.to_bytes()?))?;
        self.remote_workspace = remote;
        let mut plan = self.new_session_plan(id, Some(request.into()), fingerprint.into(), 1)?;
        plan.remote_identity = Some((device.into(), self.workspace_owner().into()));
        Ok(plan)
    }

    /// Commit a fully prepared resume while the caller still holds the old
    /// Agent. Only the infallible Agent replacement may follow this method.
    pub(crate) fn commit_resumed_session(
        &mut self,
        id: &str,
        session: &crate::session::SessionStore,
    ) -> Result<(), String> {
        self.commit_resumed_session_receipt(id, session, None)
    }

    #[cfg(feature = "remote")]
    pub(crate) fn commit_remote_resumed_session(
        &mut self,
        id: &str,
        session: &crate::session::SessionStore,
        device: &str,
        request: &str,
        fingerprint: &str,
        owner: &str,
    ) -> Result<(), String> {
        self.commit_resumed_session_receipt(
            id,
            session,
            Some((device, request, fingerprint, owner)),
        )
    }

    pub(crate) fn refresh_owner_control(&mut self, id: &str, agent: &crate::core::Agent) {
        self.control.insert(
            id.into(),
            OwnerControl {
                project: id.into(),
                input_port: agent.input_port(),
                approval: agent.approval_coordinator(),
            },
        );
    }

    fn commit_resumed_session_receipt(
        &mut self,
        id: &str,
        session: &crate::session::SessionStore,
        receipt: Option<(&str, &str, &str, &str)>,
    ) -> Result<(), String> {
        #[cfg(feature = "remote")]
        if !self.worker_handles(id).is_empty() {
            return Err("retire project worker owners before resuming a master session".into());
        }
        let mut context = self.contexts.get(id).ok_or("project not found")?.clone();
        #[cfg(feature = "remote")]
        let previous_session = context.session_id.clone();
        let path = session.path().canonicalize().map_err(|e| e.to_string())?;
        validate_path_text(&path).map_err(|e| e.to_string())?;
        let mut sessions = self.sessions.clone();
        sessions.insert(id.to_owned(), path);
        context.session_id = session.session_id().to_owned();
        let changed = self.contexts.get(id) != Some(&context) || sessions != self.sessions;
        let mut revision = self.revision;
        if changed {
            revision = revision
                .checked_add(1)
                .ok_or("workspace revision exhausted")?;
        }
        if receipt.is_some() && !changed {
            return Err("remote resume must replace current session".into());
        }
        #[cfg(feature = "remote")]
        let mut remote_workspace = self.remote_workspace.clone();
        #[cfg(feature = "remote")]
        if let Some((device, request, fingerprint, owner)) = receipt {
            let receipt = remote_workspace
                .receipts
                .iter_mut()
                .find(|receipt| receipt.device_id == device && receipt.request_id == request)
                .ok_or("missing resume reservation")?;
            if receipt.fingerprint != fingerprint || !receipt.result.is_null() {
                return Err("resume reservation conflict".into());
            }
            receipt.result = serde_json::json!({"request_id":request,"project_id":id,"old_session_id":previous_session,
                "new_session_id":context.session_id,"required_owner":owner,"workspace_revision":revision,
                "active_project_id":self.workspace.active().map(|tab|tab.id().as_str())});
        }
        if let Some(checkpoint) = &mut self.checkpoint {
            let bytes = core_checkpoint(&self.workspace, &sessions, revision, &self.subtabs)?;
            #[cfg(feature = "remote")]
            let remote = receipt
                .is_some()
                .then(|| remote_workspace.to_bytes())
                .transpose()?;
            #[cfg(not(feature = "remote"))]
            let remote: Option<Vec<u8>> = None;
            checkpoint.commit(&bytes, remote.as_deref())?;
        }
        self.sessions = sessions;
        self.contexts.insert(id.to_owned(), context);
        self.revision = revision;
        #[cfg(feature = "remote")]
        {
            self.remote_workspace = remote_workspace;
        }
        if changed {
            #[cfg(feature = "remote")]
            crate::remote::wakeup::notify(&previous_session);
            self.notify_workspace_sessions();
        }
        Ok(())
    }
    /// Enable a session-scoped checkpoint shared by both production hosts.
    /// Strict validation precedes owner preparation; a failed restore leaves
    /// the initial owner usable and returns an explicit error to the host.
    pub fn restore_checkpoint(&mut self) -> Result<bool, String> {
        let path = self
            .session_root
            .parent()
            .ok_or("missing session parent")?
            .join("project-workspace.json");
        let bytes = read_owner_checkpoint(&path)?;
        let remote_path = path.with_file_name(REMOTE_STATE_FILE);
        let Some(bytes) = bytes else {
            let checkpoint = OwnerCheckpoint {
                path,
                previous: None,
                remote_previous: None,
            };
            #[cfg(feature = "remote")]
            let checkpoint = {
                // Remote state never outlives the project checkpoint it describes.
                let mut checkpoint = checkpoint;
                checkpoint.remote_previous = read_owner_checkpoint(&remote_path)?;
                let mut remote = RemoteWorkspaceState::default();
                if remote.import_prompt_journals(&self.sessions)?
                    || checkpoint.remote_previous.is_some()
                {
                    checkpoint.commit(&self.core_bytes()?, Some(&remote.to_bytes()?))?;
                }
                self.remote_workspace = remote;
                checkpoint
            };
            self.checkpoint = Some(checkpoint);
            return Ok(false);
        };
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Saved {
            schema_version: u16,
            workspace: serde_json::Value,
            sessions: std::collections::BTreeMap<String, PathBuf>,
            #[serde(default)]
            workspace_revision: u64,
            /// Remote state written inside the project checkpoint before ZE-510.
            #[serde(default)]
            remote_workspace: Option<serde_json::Map<String, serde_json::Value>>,
            #[serde(default)]
            subtabs: std::collections::BTreeMap<String, crate::worktree::subtab::SubtabState>,
        }
        let mut saved: Saved = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if saved.schema_version != 1 {
            return Err("unsupported project owner checkpoint".into());
        }
        let mut revision = saved.workspace_revision;
        let legacy = saved
            .remote_workspace
            .take()
            .map(|mut legacy| {
                revision = legacy
                    .remove("revision")
                    .and_then(|revision| revision.as_u64())
                    .ok_or("invalid legacy workspace revision")?;
                serde_json::to_vec(&legacy).map_err(|e| e.to_string())
            })
            .transpose()?;
        let workspace = ProjectWorkspace::from_json_bytes(
            &serde_json::to_vec(&saved.workspace).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        if saved.sessions.len() != workspace.tabs().len()
            || saved.sessions.iter().any(|(id, path)| {
                !workspace.tabs().iter().any(|tab| tab.id().as_str() == id)
                    || !path.is_absolute()
                    || validate_path_text(path).is_err()
            })
        {
            return Err("invalid project session mapping".into());
        }
        for (id, state) in &saved.subtabs {
            let tab = workspace
                .tabs()
                .iter()
                .find(|tab| tab.id().as_str() == id)
                .ok_or("subtabs belong to unknown project")?;
            state.validate(id, tab.cwd())?;
        }
        let mut checkpoint = OwnerCheckpoint {
            path,
            previous: Some(bytes.clone()),
            remote_previous: None,
        };
        // Only a remote build reads remote state; any build moves a legacy
        // inline copy out unchanged.
        if cfg!(feature = "remote") || legacy.is_some() {
            checkpoint.remote_previous = read_owner_checkpoint(&remote_path)?;
        }
        // Never adopt a checkpoint naming an unreadable journal; a remote
        // build proves this while importing journal admissions below.
        #[cfg(not(feature = "remote"))]
        for path in saved.sessions.values() {
            crate::session::SessionStore::open_existing(path).map_err(|e| e.to_string())?;
        }
        #[cfg(feature = "remote")]
        let remote = {
            let mut remote: RemoteWorkspaceState = legacy
                .as_ref()
                .or(checkpoint.remote_previous.as_ref())
                .map(|bytes| serde_json::from_slice(bytes).map_err(|e| e.to_string()))
                .transpose()?
                .unwrap_or_default();
            remote.validate(revision)?;
            // Import legacy journal admissions once, before any remote mutation can reuse their IDs.
            if remote.import_prompt_journals(&saved.sessions)? || legacy.is_some() {
                checkpoint.commit(&bytes, Some(&remote.to_bytes()?))?;
            }
            remote
        };
        if legacy.is_some() {
            #[cfg(not(feature = "remote"))]
            checkpoint.commit(&bytes, legacy.as_deref())?;
            // Only now that remote-state.json holds it may the legacy copy go.
            let bytes =
                core_checkpoint(&saved.workspace, &saved.sessions, revision, &saved.subtabs)?;
            checkpoint.commit(&bytes, None)?;
        }
        // Adopt the checkpoint even when a saved project fails to prepare
        // (for example a stale saved model digest): a failed publish leaves
        // the pool and the files untouched, so they stay the CAS baseline,
        // and a later new session still has a durable owner to commit against.
        // Restore is adoption, not a new checkpoint publication using stale in-memory receipts.
        self.checkpoint = None;
        let published = self.publish(workspace, &saved.sessions);
        self.checkpoint = Some(checkpoint);
        self.revision = revision;
        #[cfg(feature = "remote")]
        {
            self.remote_workspace = remote;
        }
        published?;
        self.subtabs = saved.subtabs;
        Ok(true)
    }
    pub fn subtab_state(
        &self,
        project: &str,
    ) -> Result<crate::worktree::subtab::SubtabState, String> {
        let tab = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("unknown project")?;
        self.subtabs
            .get(project)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| crate::worktree::subtab::SubtabState::main(project, tab.cwd()))
    }
    pub fn has_subtab_state(&self, project: &str) -> bool {
        self.subtabs.contains_key(project)
    }
    pub fn subtab_execution(
        &self,
        project: &str,
    ) -> Result<crate::worktree::subtab::SubtabExecution, String> {
        let state = self.subtab_state(project)?;
        let tab = state
            .tabs
            .into_iter()
            .find(|tab| tab.id == state.active_id)
            .ok_or("missing selected subtab")?;
        let project_root = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("unknown project")?
            .cwd()
            .to_owned();
        Ok(crate::worktree::subtab::SubtabExecution { tab, project_root })
    }

    pub fn workspace(&self) -> &ProjectWorkspace {
        &self.workspace
    }
    #[cfg(feature = "remote")]
    pub fn workspace_owner(&self) -> &str {
        &self.remote_owner
    }
    pub fn workspace_revision(&self) -> u64 {
        self.revision
    }
    #[cfg(feature = "remote")]
    pub(super) fn core_bytes(&self) -> Result<Vec<u8>, String> {
        core_checkpoint(
            &self.workspace,
            &self.sessions,
            self.revision,
            &self.subtabs,
        )
    }
    pub fn has_workspace_checkpoint(&self) -> bool {
        self.checkpoint.is_some()
    }

    pub fn sessions(&self) -> &std::collections::BTreeMap<String, PathBuf> {
        &self.sessions
    }
    pub fn owner(&self, id: &str) -> Option<std::sync::Arc<std::sync::Mutex<crate::core::Agent>>> {
        self.owners.get(id).cloned()
    }

    pub fn close_all(&self) {
        for owner in self.owners.values() {
            if let Ok(mut agent) = owner.lock() {
                agent.close();
            }
        }
        #[cfg(feature = "remote")]
        for worker in self.worker_owners.values() {
            if let Ok(mut agent) = worker.agent().lock() {
                agent.close();
            }
        }
    }
    pub fn owner_handles(
        &self,
    ) -> Vec<(String, std::sync::Arc<std::sync::Mutex<crate::core::Agent>>)> {
        self.owners
            .iter()
            .map(|(id, owner)| (id.clone(), owner.clone()))
            .collect()
    }
    /// Control handles for every project owner, keyed by project id.  Unlike
    /// [`Self::owner_handles`] these need no lock, so they stay reachable
    /// while an owner is running or waiting for an approval.
    pub fn control_handles(&self) -> Vec<(String, OwnerControl)> {
        self.control
            .iter()
            .map(|(id, control)| (id.clone(), control.clone()))
            .collect()
    }
    /// Control handles for one project owner.  `None` means no owner is
    /// published under that id -- it never means the owner is busy.
    pub fn control(&self, id: &str) -> Option<OwnerControl> {
        self.control.get(id).cloned()
    }
    pub fn active(&self) -> std::sync::Arc<std::sync::Mutex<crate::core::Agent>> {
        self.owner(
            self.workspace
                .active()
                .expect("committed project")
                .id()
                .as_str(),
        )
        .expect("prepared owner")
    }
    /// Prepare configuration, durable session and tool cwd before publishing a
    /// new active ID. Existing running owners need no lock for selection.
    pub fn publish(
        &mut self,
        candidate: ProjectWorkspace,
        saved_sessions: &std::collections::BTreeMap<String, PathBuf>,
    ) -> Result<(), String> {
        let tab = candidate.active().ok_or("no active project")?;
        #[cfg(feature = "remote")]
        let mut remote_workspace = self.remote_workspace.clone();
        let id = tab.id().as_str().to_owned();
        let mut subtabs = self.subtabs.clone();
        subtabs.retain(|id, _| candidate.tabs().iter().any(|tab| tab.id().as_str() == id));
        let mut next_sessions = std::collections::BTreeMap::new();
        for tab in candidate.tabs() {
            let key = tab.id().as_str();
            let path = saved_sessions
                .get(key)
                .or_else(|| self.sessions.get(key))
                .or_else(|| (key == self.initial_session.0).then_some(&self.initial_session.1))
                .cloned()
                .unwrap_or_else(|| self.session_root.join(key).join("session.jsonl"));
            let path = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .map_err(|e| e.to_string())?
                    .join(path)
            };
            validate_path_text(&path).map_err(|e| e.to_string())?;
            next_sessions.insert(key.to_owned(), path);
        }
        // An explicit session resume may change a retained project's journal.
        // Restore its actual Agent instead of keeping the startup handle and
        // publishing only the saved label/session metadata.
        let replaced_owners: Vec<_> = self
            .owners
            .iter()
            .filter(|(key, _)| next_sessions.get(*key) != self.sessions.get(*key))
            .map(|(_, owner)| owner.clone())
            .collect();
        let mut replaced_guards = Vec::new();
        for owner in &replaced_owners {
            let agent = owner
                .try_lock()
                .map_err(|_| "Project is running; cancel or wait before replacing it")?;
            if agent.phase() == crate::core::AgentPhase::Running
                || agent.input_port().has_pending()
                || agent.input_port().is_preparing()
            {
                return Err("Project is running".into());
            }
            replaced_guards.push(agent);
        }
        #[cfg(feature = "remote")]
        let replaced_workers: Vec<_> = self
            .worker_owners
            .iter()
            .filter(|(_, worker)| {
                next_sessions.get(&worker.control().project)
                    != self.sessions.get(&worker.control().project)
            })
            .map(|(key, worker)| (key.clone(), worker.clone()))
            .collect();
        #[cfg(feature = "remote")]
        let mut worker_guards = Vec::new();
        #[cfg(feature = "remote")]
        for (_, worker) in &replaced_workers {
            let agent = worker
                .agent()
                .try_lock()
                .map_err(|_| "project worker is busy")?;
            if worker.runtime_owned() || !crate::worktree::worker::WorkerOwner::idle(&agent) {
                return Err("project worker is busy".into());
            }
            worker_guards.push(agent);
        }
        let prepared =
            if self.owners.contains_key(&id) && self.sessions.get(&id) == next_sessions.get(&id) {
                None
            } else {
                Some(
                    crate::core::Agent::prepare_project_with_approval(
                        next_sessions.get(&id).ok_or("missing project session")?,
                        tab.cwd(),
                        self.overrides.clone(),
                        self.echo_fixture,
                        self.auto_approve,
                    )
                    .map_err(|e| e.to_string())?,
                )
            };
        #[cfg(feature = "remote")]
        let pending_receipt = self.pending_remote_receipt.is_some();
        #[cfg(not(feature = "remote"))]
        let pending_receipt = false;
        let changed =
            candidate != self.workspace || next_sessions != self.sessions || pending_receipt;
        #[cfg(feature = "remote")]
        let previous_sessions: Vec<_> = if changed {
            self.contexts
                .values()
                .map(|context| context.session_id.clone())
                .collect()
        } else {
            Vec::new()
        };
        let mut revision = self.revision;
        if changed {
            revision = revision
                .checked_add(1)
                .ok_or("workspace revision exhausted")?;
        }
        #[cfg(feature = "remote")]
        if let Some(receipt) = &self.pending_remote_receipt {
            if remote_workspace.receipts.len() >= 128 {
                return Err("workspace receipt capacity exhausted".into());
            }
            remote_workspace.receipts.push(receipt.clone());
        }
        if let Some(checkpoint) = &mut self.checkpoint {
            let bytes = core_checkpoint(&candidate, &next_sessions, revision, &subtabs)?;
            #[cfg(feature = "remote")]
            let remote = self
                .pending_remote_receipt
                .is_some()
                .then(|| remote_workspace.to_bytes())
                .transpose()?;
            #[cfg(not(feature = "remote"))]
            let remote: Option<Vec<u8>> = None;
            checkpoint.commit(&bytes, remote.as_deref())?;
        }
        for agent in &mut replaced_guards {
            agent.close();
        }
        #[cfg(feature = "remote")]
        for mut agent in worker_guards {
            agent.close();
        }
        #[cfg(feature = "remote")]
        for (key, _) in &replaced_workers {
            self.worker_owners.remove(key);
        }
        self.owners.retain(|key, owner| {
            let keep = next_sessions.get(key) == self.sessions.get(key);
            if !keep && let Ok(mut agent) = owner.try_lock() {
                agent.close();
            }
            keep
        });
        self.contexts.retain(|id, _| self.owners.contains_key(id));
        self.control
            .retain(|_, control| self.owners.contains_key(&control.project));
        if let Some(agent) = prepared {
            self.contexts
                .insert(id.clone(), ProjectContext::from_agent(&id, &agent));
            // Published here, while the owner is still exclusively ours, so a
            // host never has to take its execution lock to reach it later.
            self.control.insert(
                id.clone(),
                OwnerControl {
                    project: id.clone(),
                    input_port: agent.input_port(),
                    approval: agent.approval_coordinator(),
                },
            );
            self.owners
                .insert(id, std::sync::Arc::new(std::sync::Mutex::new(agent)));
        }
        self.sessions = next_sessions;
        self.workspace = candidate;
        self.revision = revision;
        #[cfg(feature = "remote")]
        {
            self.remote_workspace = remote_workspace;
        }
        self.subtabs = subtabs;
        if changed {
            #[cfg(feature = "remote")]
            for session in previous_sessions {
                crate::remote::wakeup::notify(&session);
            }
            self.notify_workspace_sessions();
        }
        Ok(())
    }
    pub(super) fn notify_workspace_sessions(&self) {
        #[cfg(feature = "remote")]
        for context in self.contexts.values() {
            crate::remote::wakeup::notify(&context.session_id);
        }
    }
    pub fn open(&mut self, cwd: Option<&Path>) -> Result<OpenOutcome, String> {
        let base = self.workspace.active().ok_or("no active project")?.cwd();
        let (candidate, outcome) = self
            .workspace
            .with_directory(cwd, base)
            .map_err(|e| e.to_string())?;
        self.publish(candidate, &Default::default())?;
        Ok(outcome)
    }
    pub fn select(&mut self, id: &str) -> Result<(), String> {
        let tab = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == id)
            .ok_or("project not found")?;
        let candidate = self
            .workspace
            .with_active(tab.id())
            .map_err(|e| e.to_string())?;
        self.publish(candidate, &Default::default())
    }
    pub fn close(&mut self, id: &str) -> Result<(), String> {
        let tab = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == id)
            .ok_or("project not found")?;
        let candidate = self
            .workspace
            .without_project(tab.id())
            .map_err(|e| e.to_string())?;
        self.publish(candidate, &Default::default())
    }
}
