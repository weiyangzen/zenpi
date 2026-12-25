//! Subtab commits, worker-owner capacity & quota intents, and worktree intent reconciliation.

#[cfg(feature = "remote")]
use std::path::Path;

use super::ProjectOwnerPool;
use super::checkpoint::core_checkpoint;
#[cfg(feature = "remote")]
use super::remote_state::{QuotaIntent, WorkspaceReceipt, WorktreeIntent};
#[cfg(feature = "remote")]
use super::worktree_git::{list_worktrees, managed_worktree_path, validate_registered_worktree};

impl ProjectOwnerPool {
    #[cfg(feature = "remote")]
    /// Check the whole ownership range before preparing any new journals.
    pub(crate) fn worker_capacity_available(
        &self,
        project: &str,
        subtab: &str,
        start: u16,
        end: u16,
    ) -> Result<bool, String> {
        if start > end || end > crate::runtime::MAX_CONCURRENCY {
            return Err("invalid worker capacity range".into());
        }
        let session = &self
            .context(project)
            .ok_or("unknown worker project")?
            .session_id;
        let keys = (start..end)
            .map(|slot| crate::worktree::worker::key(project, session, subtab, slot))
            .collect::<Result<Vec<_>, _>>()?;
        let missing = keys
            .iter()
            .filter(|key| !self.worker_owners.contains_key(*key))
            .count();
        Ok(self.worker_owners.len() + missing <= crate::worktree::worker::MAX_WORKER_OWNERS)
    }

    #[cfg(feature = "remote")]
    /// Prepare an independent slot from host-owned subtab state, not a client path.
    pub fn worker_owner(
        &mut self,
        project: &str,
        subtab: &str,
        slot: u16,
    ) -> Result<crate::worktree::worker::WorkerOwner, String> {
        if !self.has_workspace_checkpoint() {
            return Err("worker requires a durable owner checkpoint".into());
        }
        let mut execution = self.subtab_execution(project)?;
        execution.tab = self
            .subtab_state(project)?
            .tabs
            .into_iter()
            .find(|tab| tab.id == subtab)
            .ok_or("unknown worker subtab")?;
        if slot >= execution.tab.concurrency || slot >= crate::runtime::MAX_CONCURRENCY {
            return Err("worker slot exceeds the host-owned quota".into());
        }
        execution.validate()?;
        let session = &self
            .context(project)
            .ok_or("unknown worker project")?
            .session_id;
        let key = crate::worktree::worker::key(project, session, subtab, slot)?;
        if let Some(owner) = self.worker_owners.get(&key) {
            return Ok(owner.clone());
        }
        if self.worker_owners.len() >= crate::worktree::worker::MAX_WORKER_OWNERS {
            return Err("worker owner capacity exhausted".into());
        }
        let master = self.owner(project).ok_or("missing worker master")?;
        let master = master.try_lock().map_err(|_| "worker master is busy")?;
        if master.session().session_id() != session {
            return Err("worker master session changed; refresh host context".into());
        }
        if master.phase() != crate::core::AgentPhase::Idle
            || master.input_port().has_pending()
            || master.input_port().is_preparing()
        {
            return Err("worker master is busy".into());
        }
        let owner = crate::worktree::worker::WorkerOwner::prepare(
            project,
            session,
            self.sessions
                .get(project)
                .ok_or("missing worker master journal")?,
            execution,
            slot,
            master.project_overrides(),
            master.backend_name() == "echo",
            self.auto_approve,
        )?;
        self.worker_owners.insert(key, owner.clone());
        Ok(owner)
    }

    #[cfg(feature = "remote")]
    /// Stage exclusive new slots against a durable, unresolved growth intent.
    pub(crate) fn claim_quota_growth(
        &mut self,
        device: &str,
        request: &str,
        fingerprint: &str,
        scope: (&str, &str, &str, u64),
        configured: u16,
        capacity: u16,
    ) -> Result<
        Vec<(
            crate::worktree::worker::WorkerOwner,
            crate::worktree::worker::WorkerClaim,
        )>,
        String,
    > {
        let receipt = self
            .remote_workspace
            .receipts
            .iter()
            .find(|receipt| {
                receipt.device_id == device
                    && receipt.request_id == request
                    && receipt.fingerprint == fingerprint
            })
            .ok_or("missing quota growth reservation")?;
        let intent = receipt
            .quota_intent
            .as_ref()
            .filter(|_| receipt.result.is_null())
            .ok_or("quota growth intent is settled or missing")?;
        let (project, session, subtab, revision) = scope;
        let base = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("unknown quota growth project")?
            .cwd();
        intent.validate(receipt, base)?;
        let before = intent
            .before
            .tabs
            .iter()
            .find(|tab| tab.id == subtab)
            .ok_or("unknown quota growth tab")?;
        let target = intent
            .candidate
            .tabs
            .iter()
            .find(|tab| tab.id == subtab)
            .ok_or("missing quota growth candidate")?;
        if intent.request.project_id.as_deref() != Some(project)
            || intent.request.session_id.as_deref() != Some(session)
            || self
                .context(project)
                .map(|context| context.session_id.as_str())
                != Some(session)
            || intent.request.expected_revision != Some(self.workspace_revision())
            || intent.before != self.subtab_state(project)?
            || intent.before.revision != revision
            || before.concurrency != configured
            || target.concurrency <= capacity
        {
            return Err("quota growth scope, revision or capacity mismatch".into());
        }
        let mut execution = self.subtab_execution(project)?;
        execution.tab = target.clone();
        execution.validate()?;
        let master = self.owner(project).ok_or("missing quota growth master")?;
        let guard = master
            .try_lock()
            .map_err(|_| "quota growth master is busy")?;
        if guard.session().session_id() != session
            || !crate::worktree::worker::WorkerOwner::idle(&guard)
        {
            return Err("quota growth master is busy or changed".into());
        }
        let keys: Vec<_> = (capacity..target.concurrency)
            .map(|slot| crate::worktree::worker::key(project, session, subtab, slot))
            .collect::<Result<_, _>>()?;
        let missing = keys
            .iter()
            .filter(|key| !self.worker_owners.contains_key(*key))
            .count();
        if self.worker_owners.len() + missing > crate::worktree::worker::MAX_WORKER_OWNERS {
            return Err("quota growth owner capacity exhausted".into());
        }
        // Publish handles only after every new writer and runtime claim succeeds.
        // Staged claims/leases release automatically on any preparation failure.
        let mut added = Vec::new();
        for (slot, key) in (capacity..target.concurrency).zip(&keys) {
            let worker = match self.worker_owners.get(key) {
                Some(worker) => worker.clone(),
                None => crate::worktree::worker::WorkerOwner::prepare(
                    project,
                    session,
                    self.sessions
                        .get(project)
                        .ok_or("missing quota growth journal")?,
                    execution.clone(),
                    slot,
                    guard.project_overrides(),
                    guard.backend_name() == "echo",
                    self.auto_approve,
                )?,
            };
            let claim = worker.claim_runtime()?;
            added.push((worker, claim));
        }
        for (key, (worker, _)) in keys.into_iter().zip(&added) {
            self.worker_owners.insert(key, worker.clone());
        }
        Ok(added)
    }

    #[cfg(feature = "remote")]
    /// Worker controls remain reachable without taking an execution lock.
    pub fn worker_handles(&self, project: &str) -> Vec<crate::worktree::worker::WorkerOwner> {
        self.worker_owners
            .values()
            .filter(|owner| owner.control().project == project)
            .cloned()
            .collect()
    }

    #[cfg(feature = "remote")]
    /// Retire idle owners before replacing their master. Caller-held handles
    /// keep leases alive, but closed Agents cannot admit another turn.
    pub fn retire_worker_owners(&mut self, project: &str) -> Result<(), String> {
        let workers = self.worker_handles(project);
        let mut guards = Vec::new();
        for worker in &workers {
            let guard = worker
                .agent()
                .try_lock()
                .map_err(|_| "project worker is busy")?;
            if worker.runtime_owned() || !crate::worktree::worker::WorkerOwner::idle(&guard) {
                return Err("project worker is busy".into());
            }
            guards.push(guard);
        }
        for mut guard in guards {
            guard.close();
        }
        self.worker_owners
            .retain(|_, worker| worker.control().project != project);
        Ok(())
    }

    #[cfg(feature = "remote")]
    fn retired_workers(
        &self,
        project: &str,
        candidate: &crate::worktree::subtab::SubtabState,
    ) -> Vec<String> {
        let Some(context) = self.context(project) else {
            return Vec::new();
        };
        self.worker_owners
            .iter()
            .filter(|(key, owner)| {
                owner.control().project == project
                    && !candidate.tabs.iter().any(|tab| {
                        tab.id == owner.execution().tab.id
                            && tab.root == owner.execution().tab.root
                            && tab.kind == owner.execution().tab.kind
                            && (0..tab.concurrency).any(|slot| {
                                crate::worktree::worker::key(
                                    project,
                                    &context.session_id,
                                    &tab.id,
                                    slot,
                                )
                                .as_ref()
                                    == Ok(*key)
                            })
                    })
            })
            .map(|(key, _)| key.clone())
            .collect()
    }
    /// Local and remote adapters commit the same stable-ID domain, never a view index.
    pub fn commit_subtabs(
        &mut self,
        project: &str,
        expected_revision: u64,
        candidate: crate::worktree::subtab::SubtabState,
    ) -> Result<(), String> {
        let before = self.subtab_state(project)?;
        if before.revision != expected_revision {
            return Err("subtab revision conflict".into());
        }
        let tab = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("unknown project")?;
        candidate.validate(project, tab.cwd())?;
        if candidate == before {
            return Ok(());
        }
        if candidate.revision
            != expected_revision
                .checked_add(1)
                .ok_or("subtab revision exhausted")?
        {
            return Err("invalid subtab revision transition".into());
        }
        #[cfg(feature = "remote")]
        let workers = self.worker_handles(project);
        #[cfg(feature = "remote")]
        let mut guards = Vec::new();
        #[cfg(feature = "remote")]
        for worker in &workers {
            let guard = worker
                .agent()
                .try_lock()
                .map_err(|_| "subtab worker is busy")?;
            if worker.runtime_owned() || !crate::worktree::worker::WorkerOwner::idle(&guard) {
                return Err("subtab worker is busy".into());
            }
            guards.push(guard);
        }
        #[cfg(feature = "remote")]
        let retired = self.retired_workers(project, &candidate);
        let mut subtabs = self.subtabs.clone();
        subtabs.insert(project.into(), candidate);
        let bytes = core_checkpoint(&self.workspace, &self.sessions, self.revision, &subtabs)?;
        self.checkpoint
            .as_mut()
            .ok_or("subtabs require a durable owner checkpoint")?
            .commit(&bytes, None)?;
        self.subtabs = subtabs;
        #[cfg(feature = "remote")]
        for (worker, mut guard) in workers.iter().zip(guards) {
            if retired.iter().any(|key| {
                self.worker_owners
                    .get(key)
                    .is_some_and(|old| std::ptr::eq(old.agent(), worker.agent()))
            }) {
                guard.close();
            }
        }
        #[cfg(feature = "remote")]
        for key in retired {
            self.worker_owners.remove(&key);
        }
        #[cfg(feature = "remote")]
        if let Some(context) = self.contexts.get(project) {
            crate::remote::wakeup::notify(&context.session_id);
        }
        Ok(())
    }
    pub fn migrate_legacy_subtabs(
        &mut self,
        project: &str,
        legacy: &[crate::worktree::subtab::LegacySubtab],
        active_index: usize,
    ) -> Result<(), String> {
        if self.subtabs.contains_key(project) {
            return Err("subtabs already migrated; host state is authoritative".into());
        }
        let tab = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("unknown project")?;
        let mut candidate = crate::worktree::subtab::SubtabState::migrate(
            project,
            tab.cwd(),
            legacy,
            active_index,
        )?;
        candidate.revision = 1;
        self.commit_subtabs(project, 0, candidate)
    }
    #[cfg(feature = "remote")]
    pub(crate) fn commit_remote_subtabs(
        &mut self,
        project: &str,
        candidate: crate::worktree::subtab::SubtabState,
        device: &str,
        request: &str,
        fingerprint: &str,
    ) -> Result<serde_json::Value, String> {
        self.commit_remote_subtabs_inner(project, candidate, device, request, fingerprint, None)
    }

    #[cfg(feature = "remote")]
    pub(crate) fn quota_candidate(
        &self,
        device: &str,
        request: &str,
        fingerprint: &str,
        scope: (&str, &str, &str, u64),
        configured: u16,
    ) -> Result<crate::worktree::subtab::SubtabState, String> {
        let receipt = self
            .remote_workspace
            .receipts
            .iter()
            .find(|receipt| {
                receipt.device_id == device
                    && receipt.request_id == request
                    && receipt.fingerprint == fingerprint
            })
            .ok_or("missing quota reservation")?;
        let intent = receipt
            .quota_intent
            .as_ref()
            .filter(|_| receipt.result.is_null())
            .ok_or("quota intent settled or missing")?;
        let (project, session, subtab, revision) = scope;
        let base = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("unknown quota project")?
            .cwd();
        intent.validate(receipt, base)?;
        if intent.request.project_id.as_deref() != Some(project)
            || intent.request.session_id.as_deref() != Some(session)
            || self
                .context(project)
                .map(|context| context.session_id.as_str())
                != Some(session)
            || intent.request.expected_revision != Some(self.workspace_revision())
            || intent.before != self.subtab_state(project)?
            || intent.before.revision != revision
            || !intent
                .before
                .tabs
                .iter()
                .any(|tab| tab.id == subtab && tab.concurrency == configured)
            || !matches!(&intent.request.payload, crate::remote::protocol::Message::Request { arguments, .. } if arguments["subtab_id"] == subtab)
        {
            return Err("quota reservation scope or state changed".into());
        }
        Ok(intent.candidate.clone())
    }

    #[cfg(feature = "remote")]
    pub(crate) fn commit_runtime_quota(
        &mut self,
        device: &str,
        request: &str,
        fingerprint: &str,
        scope: (&str, &str, &str, u64),
        configured: u16,
        workers: &[crate::worktree::worker::WorkerOwner],
    ) -> Result<serde_json::Value, String> {
        let candidate = self.quota_candidate(device, request, fingerprint, scope, configured)?;
        let owner = self.owner(scope.0).ok_or("missing quota master")?;
        let guard = owner.try_lock().map_err(|_| "quota master is busy")?;
        if !crate::worktree::worker::WorkerOwner::idle(&guard) {
            return Err("quota master is busy".into());
        }
        self.commit_remote_subtabs_inner(
            scope.0,
            candidate,
            device,
            request,
            fingerprint,
            Some((scope.1, scope.2, workers)),
        )
    }

    #[cfg(feature = "remote")]
    fn commit_remote_subtabs_inner(
        &mut self,
        project: &str,
        candidate: crate::worktree::subtab::SubtabState,
        device: &str,
        request: &str,
        fingerprint: &str,
        runtime: Option<(&str, &str, &[crate::worktree::worker::WorkerOwner])>,
    ) -> Result<serde_json::Value, String> {
        let before = self.subtab_state(project)?;
        let tab = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("unknown project")?;
        candidate.validate(project, tab.cwd())?;
        let workers = self.worker_handles(project);
        let mut guards = Vec::new();
        for worker in &workers {
            if let Some((session, subtab, claimed)) = runtime {
                let execution = worker.execution();
                if execution.tab.id != subtab && worker.master_session_id() == session {
                    let unchanged = before
                        .tabs
                        .iter()
                        .find(|tab| tab.id == execution.tab.id)
                        .zip(candidate.tabs.iter().find(|tab| tab.id == execution.tab.id))
                        .is_some_and(|(old, next)| {
                            old == next
                                && old.root == execution.tab.root
                                && old.kind == execution.tab.kind
                        });
                    if unchanged {
                        continue;
                    }
                }
                if claimed
                    .iter()
                    .any(|owned| std::ptr::eq(owned.agent(), worker.agent()))
                {
                    if !worker.runtime_owned()
                        || worker.master_session_id() != session
                        || worker.execution().tab.id != subtab
                    {
                        return Err("quota runtime ownership mismatch".into());
                    }
                    continue;
                }
            }
            let guard = worker
                .agent()
                .try_lock()
                .map_err(|_| "subtab worker is busy")?;
            if worker.runtime_owned() || !crate::worktree::worker::WorkerOwner::idle(&guard) {
                return Err("subtab worker is busy".into());
            }
            guards.push((worker, guard));
        }
        let retired: Vec<_> = self
            .retired_workers(project, &candidate)
            .into_iter()
            .filter(|key| {
                !self
                    .worker_owners
                    .get(key)
                    .is_some_and(|worker| worker.runtime_owned())
            })
            .collect();
        if candidate.revision
            != before
                .revision
                .checked_add(1)
                .ok_or("subtab revision exhausted")?
        {
            return Err("invalid subtab revision transition".into());
        }
        let mut remote = self.remote_workspace.clone();
        let reserved = remote
            .receipts
            .iter()
            .position(|receipt| receipt.device_id == device && receipt.request_id == request);
        if reserved.is_some_and(|index| {
            remote.receipts[index].fingerprint != fingerprint
                || !remote.receipts[index].result.is_null()
        }) {
            return Err("workspace receipt already settled or conflicted".into());
        }
        if let Some(intent) =
            reserved.and_then(|index| remote.receipts[index].quota_intent.as_ref())
            && (intent.before != before
                || intent.candidate != candidate
                || intent.request.project_id.as_deref() != Some(project)
                || intent.request.expected_revision != Some(self.workspace_revision())
                || intent.request.session_id.as_deref()
                    != self
                        .context(project)
                        .map(|context| context.session_id.as_str()))
        {
            return Err("quota reservation no longer matches committed state".into());
        }
        if reserved.is_none() && remote.receipts.len() >= 128 {
            return Err("workspace receipt capacity exhausted".into());
        }
        let revision = self
            .revision
            .checked_add(1)
            .ok_or("workspace revision exhausted")?;
        let receipt_owner = reserved
            .and_then(|index| {
                remote.receipts[index]
                    .worktree_intent
                    .as_ref()
                    .map(|intent| &intent.request)
                    .or_else(|| {
                        remote.receipts[index]
                            .quota_intent
                            .as_ref()
                            .map(|intent| &intent.request)
                    })
            })
            .and_then(|request| request.required_owner.as_deref())
            .unwrap_or(&self.remote_owner);
        let result = serde_json::json!({"workspace_revision":revision, "active_project_id":self.workspace.active().map(|tab| tab.id().as_str()),
            "required_owner":receipt_owner, "project_id":project, "active_subtab_id":candidate.active_id, "subtab_revision":candidate.revision});
        let receipt = WorkspaceReceipt {
            device_id: device.into(),
            request_id: request.into(),
            fingerprint: fingerprint.into(),
            result: result.clone(),
            worktree_intent: None,
            quota_intent: None,
        };
        if let Some(index) = reserved {
            remote.receipts[index] = receipt;
        } else {
            remote.receipts.push(receipt);
        }
        let mut subtabs = self.subtabs.clone();
        subtabs.insert(project.into(), candidate);
        let bytes = core_checkpoint(&self.workspace, &self.sessions, revision, &subtabs)?;
        self.checkpoint
            .as_mut()
            .ok_or("subtabs require a durable owner checkpoint")?
            .commit(&bytes, Some(&remote.to_bytes()?))?;
        self.subtabs = subtabs;
        self.revision = revision;
        for (worker, mut guard) in guards {
            if retired.iter().any(|key| {
                self.worker_owners
                    .get(key)
                    .is_some_and(|old| std::ptr::eq(old.agent(), worker.agent()))
            }) {
                guard.close();
            }
        }
        for key in retired {
            self.worker_owners.remove(&key);
        }
        self.remote_workspace = remote;
        self.notify_workspace_sessions();
        Ok(result)
    }

    #[cfg(feature = "remote")]
    /// Reserve exact identity before any scheduler application. This does not
    /// change configured quota or prove a runtime applied it.
    pub(crate) fn reserve_remote_quota(
        &mut self,
        device: &str,
        request: &crate::remote::protocol::Envelope,
        fingerprint: &str,
        candidate: &crate::worktree::subtab::SubtabState,
    ) -> Result<(), String> {
        let id = request.id.as_deref().ok_or("missing quota request ID")?;
        let project = request
            .project_id
            .as_deref()
            .ok_or("missing quota project")?;
        if self
            .workspace_receipt(device, id, fingerprint)
            .map_err(|_| "quota identity conflict or capacity")?
            .is_some()
        {
            return Err("quota request already reserved".into());
        }
        if self.quota_intent_pending() {
            return Err("another quota intent owns the workspace revision".into());
        }
        let before = self.subtab_state(project)?;
        let receipt = WorkspaceReceipt {
            device_id: device.into(),
            request_id: id.into(),
            fingerprint: fingerprint.into(),
            result: serde_json::Value::Null,
            worktree_intent: None,
            quota_intent: Some(QuotaIntent {
                request: request.clone(),
                before,
                candidate: candidate.clone(),
            }),
        };
        let base = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("unknown quota project")?
            .cwd();
        if request.required_owner.as_deref() != Some(self.workspace_owner())
            || request.expected_revision != Some(self.workspace_revision())
            || request.session_id.as_deref()
                != self
                    .context(project)
                    .map(|context| context.session_id.as_str())
            || !receipt.valid(self.workspace_revision())
        {
            return Err("quota reservation owner or revision mismatch".into());
        }
        receipt
            .quota_intent
            .as_ref()
            .unwrap()
            .validate(&receipt, base)?;
        let mut remote = self.remote_workspace.clone();
        remote.receipts.push(receipt);
        let bytes = self.core_bytes()?;
        self.checkpoint
            .as_mut()
            .ok_or("quota mutation requires durable checkpoint")?
            .commit(&bytes, Some(&remote.to_bytes()?))?;
        self.remote_workspace = remote;
        Ok(())
    }

    // Quota receipts commit against the global workspace revision, even across projects.
    #[cfg(feature = "remote")]
    pub(crate) fn quota_intent_pending(&self) -> bool {
        self.remote_workspace
            .receipts
            .iter()
            .any(|receipt| receipt.result.is_null() && receipt.quota_intent.is_some())
    }

    #[cfg(feature = "remote")]
    /// Local operator evidence only; no automatic replay or runtime claim.
    pub fn unresolved_quota_intents(&self) -> Vec<serde_json::Value> {
        self.remote_workspace.receipts.iter().filter_map(|receipt| {
            let intent = receipt.quota_intent.as_ref()?;
            if !receipt.result.is_null() { return None; }
            let crate::remote::protocol::Message::Request { arguments, .. } = &intent.request.payload else { return None; };
            Some(serde_json::json!({"device_id":receipt.device_id,"request_id":receipt.request_id,"fingerprint":receipt.fingerprint,
                "project_id":intent.request.project_id,"session_id":intent.request.session_id,"subtab_id":arguments["subtab_id"],
                "concurrency":arguments["concurrency"],"workspace_revision":intent.request.expected_revision,
                "subtab_revision":intent.before.revision,"state":"unknown_outcome"}))
        }).collect()
    }

    #[cfg(feature = "remote")]
    /// Explicit local acceptance after the old runtime has stopped. Commit
    /// configuration, never replay a scheduler command or start workers.
    pub fn reconcile_quota_intent(
        &mut self,
        device: &str,
        id: &str,
    ) -> Result<serde_json::Value, String> {
        let receipt = self
            .remote_workspace
            .receipts
            .iter()
            .find(|receipt| receipt.device_id == device && receipt.request_id == id)
            .cloned()
            .ok_or("unknown quota request")?;
        if !receipt.result.is_null() {
            return Ok(receipt.result);
        }
        let intent = receipt
            .quota_intent
            .as_ref()
            .ok_or("missing recoverable quota intent")?;
        let project = intent
            .request
            .project_id
            .as_deref()
            .ok_or("missing quota project")?;
        if self.workspace_revision()
            != intent
                .request
                .expected_revision
                .ok_or("missing quota workspace revision")?
            || self.subtab_state(project)? != intent.before
            || self
                .context(project)
                .map(|context| context.session_id.as_str())
                != intent.request.session_id.as_deref()
        {
            return Err("quota intent is stale; cannot overwrite newer host state".into());
        }
        let base = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("quota project is closed")?
            .cwd();
        intent.validate(&receipt, base)?;
        let master = self.owner(project).ok_or("quota master is missing")?;
        let guard = master.try_lock().map_err(|_| "quota master is busy")?;
        if !crate::worktree::worker::WorkerOwner::idle(&guard) {
            return Err("quota master is busy".into());
        }
        // A separate host can retain a detached writer absent from this pool.
        // Hold its existing slot leases through commit; never create workers.
        let crate::remote::protocol::Message::Request { arguments, .. } = &intent.request.payload
        else {
            return Err("invalid quota intent command".into());
        };
        let subtab = arguments["subtab_id"]
            .as_str()
            .ok_or("missing quota subtab")?;
        let session = intent
            .request
            .session_id
            .as_deref()
            .ok_or("missing quota session")?;
        let directory = self
            .sessions
            .get(project)
            .ok_or("missing quota master journal")?
            .parent()
            .ok_or("missing quota journal parent")?
            .join(".zenpi/workers");
        let mut leases = Vec::new();
        for slot in 0..crate::runtime::MAX_CONCURRENCY {
            let key = crate::worktree::worker::key(project, session, subtab, slot)?;
            if !self.worker_owners.contains_key(&key)
                && let Some(lease) = crate::worktree::worker::existing_lease(
                    &directory.join(format!("{key}.lease")),
                )?
            {
                leases.push(lease);
            }
        }
        self.commit_remote_subtabs(
            project,
            intent.candidate.clone(),
            device,
            id,
            &receipt.fingerprint,
        )
    }

    #[cfg(feature = "remote")]
    /// Persist the exact identity before a Git mutation. A crash or ambiguous
    /// result remains null/unknown and cannot automatically execute again.
    pub(crate) fn reserve_remote_subtab_git(
        &mut self,
        device: &str,
        request: &crate::remote::protocol::Envelope,
        fingerprint: &str,
        candidate: &crate::worktree::subtab::SubtabState,
        path: &Path,
        branch: Option<&str>,
    ) -> Result<(), String> {
        let request_id = request.id.as_deref().ok_or("missing worktree request ID")?;
        let project = request
            .project_id
            .as_deref()
            .ok_or("missing worktree project")?;
        if self
            .workspace_receipt(device, request_id, fingerprint)
            .map_err(|_| "workspace request identity conflict or capacity")?
            .is_some()
        {
            return Err("workspace request already reserved".into());
        }
        let mut remote = self.remote_workspace.clone();
        remote.receipts.push(WorkspaceReceipt {
            device_id: device.into(),
            request_id: request_id.into(),
            fingerprint: fingerprint.into(),
            result: serde_json::Value::Null,
            worktree_intent: Some(WorktreeIntent {
                request: request.clone(),
                before: self.subtab_state(project)?,
                candidate: candidate.clone(),
                path: path.into(),
                branch: branch.map(str::to_owned),
            }),
            quota_intent: None,
        });
        let bytes = self.core_bytes()?;
        self.checkpoint
            .as_mut()
            .ok_or("Git mutation requires durable checkpoint")?
            .commit(&bytes, Some(&remote.to_bytes()?))?;
        self.remote_workspace = remote;
        Ok(())
    }

    #[cfg(feature = "remote")]
    /// Local operator surface only. No capability secrets or executable replay.
    pub fn unresolved_worktree_intents(&self) -> Vec<serde_json::Value> {
        self.remote_workspace.receipts.iter().filter(|receipt| receipt.result.is_null() && receipt.quota_intent.is_none()).map(|receipt| {
            serde_json::json!({"device_id":receipt.device_id,"request_id":receipt.request_id,
                "fingerprint":receipt.fingerprint,"intent":receipt.worktree_intent.as_ref().map(|intent|
                    serde_json::json!({"project_id":intent.request.project_id,"session_id":intent.request.session_id,
                        "operation":if intent.branch.is_some() { "create" } else { "remove" },
                        "path":intent.path,"branch":intent.branch,"subtab_revision":intent.before.revision,
                        "workspace_revision":intent.request.expected_revision})),"state":"unknown_outcome"})
        }).collect()
    }

    #[cfg(feature = "remote")]
    /// Accept the observed filesystem result, never rerun Git or delete data.
    /// A caller must be the local operator, not an authenticated remote peer.
    pub fn reconcile_worktree_intent(
        &mut self,
        device: &str,
        request_id: &str,
    ) -> Result<serde_json::Value, String> {
        let receipt = self
            .remote_workspace
            .receipts
            .iter()
            .find(|receipt| receipt.device_id == device && receipt.request_id == request_id)
            .cloned()
            .ok_or("unknown worktree request")?;
        if !receipt.result.is_null() {
            return Ok(receipt.result);
        }
        let intent = receipt
            .worktree_intent
            .as_ref()
            .ok_or("legacy unknown receipt has no recoverable Git intent")?;
        let project = intent
            .request
            .project_id
            .as_deref()
            .ok_or("missing intent project")?;
        let base = self
            .workspace
            .tabs()
            .iter()
            .find(|tab| tab.id().as_str() == project)
            .ok_or("intent project is closed")?
            .cwd()
            .to_path_buf();
        intent.validate(&receipt, &base)?;
        if self
            .workspace
            .active()
            .is_none_or(|tab| tab.id().as_str() != project)
        {
            return Err("worktree intent project is not active".into());
        }
        if self.context(project).is_none_or(|context| {
            Some(context.session_id.as_str()) != intent.request.session_id.as_deref()
        }) || self.workspace_revision()
            != intent
                .request
                .expected_revision
                .ok_or("missing intent revision")?
            || self.subtab_state(project)? != intent.before
        {
            return Err(
                "worktree intent conflicts with current session or workspace/subtab revision"
                    .into(),
            );
        }
        let owner = self.owner(project).ok_or("missing intent owner")?;
        let guard = owner.try_lock().map_err(|_| "worktree owner is busy")?;
        if guard.phase() != crate::core::AgentPhase::Idle
            || guard.input_port().has_pending()
            || guard.input_port().is_preparing()
        {
            return Err("worktree owner is busy".into());
        }
        let entries = list_worktrees(&base)?;
        if let Some(branch) = &intent.branch {
            let entry = entries
                .iter()
                .find(|entry| entry.path == intent.path)
                .ok_or("created worktree is not registered; no action replayed")?;
            if entry.branch.as_deref() != Some(branch) || entry.detached {
                return Err("created worktree branch differs from intent".into());
            }
            validate_registered_worktree(&base, &intent.path)?;
        } else {
            // Even an absent leaf is unsafe evidence beneath a replaced
            // managed-directory symlink; validate the complete boundary.
            managed_worktree_path(&base, &intent.path, false)?;
            if std::fs::symlink_metadata(&intent.path).is_ok()
                || entries.iter().any(|entry| entry.path == intent.path)
            {
                return Err(
                    "removed worktree still exists or is registered; no deletion attempted".into(),
                );
            }
            if !matches!(std::fs::symlink_metadata(&intent.path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
            {
                return Err("worktree absence cannot be proved".into());
            }
        }
        self.commit_remote_subtabs(
            project,
            intent.candidate.clone(),
            device,
            request_id,
            &receipt.fingerprint,
        )
    }
}
