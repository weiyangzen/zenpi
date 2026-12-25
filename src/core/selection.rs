//! Model, connection, reasoning-effort, and zone selection plus session snapshots.

use serde_json::Value;

use super::{
    Agent, AgentError, AgentEvent, AgentPhase, AgentSnapshot, ConnectionRejectCode,
    ConnectionSelection, ConnectionSelectionOutcome, ProcessResult, SavedSelection,
    SelectionSnapshotV1, Turn, TurnInputRequest,
};
use crate::{backend::Backend, session::SessionStore};

impl Agent {
    pub fn history(&self) -> &[Turn] {
        self.session.turns()
    }

    /// The opaque per-process owner id used for request-scope correlation.
    pub fn request_owner_id(&self) -> &str {
        &self.request_owner_id
    }

    /// The host-facing owner name, `discussion` or `arch`.
    ///
    /// A connection command addresses this label, not the opaque correlation
    /// id, because that is what a client can name without inventing state.
    pub fn owner_label(&self) -> &str {
        &self.owner_label
    }

    /// Name the host this owner serves.  Arch owners are independent agents
    /// with their own journal, so a selection must be able to tell them apart.
    pub fn set_owner_label(&mut self, label: &str) -> Result<(), AgentError> {
        if !matches!(label, "discussion" | "arch") {
            return Err(AgentError::InvalidTurn(
                "owner label must be discussion or arch".into(),
            ));
        }
        self.owner_label = label.to_owned();
        Ok(())
    }

    /// The active model identity, or `None` for the provider default.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub fn validate_model_choice(&self, model: &str) -> Result<(), AgentError> {
        self.backend.validate_model(Some(model))?;
        self.backend
            .validate_history_model(&self.selected_history()?, Some(model))?;
        Ok(())
    }

    /// The complete, versioned selection this owner is running.
    ///
    /// Built from the running backend rather than from the journal, so a host
    /// reports what is actually in effect.  It contains no secret: the
    /// credential is an identifier and the route/identity fields are digests.
    pub fn selection_state(&self) -> Result<SelectionSnapshotV1, AgentError> {
        let descriptor = self.backend.model_descriptor(self.model.as_deref())?;
        Self::selection_snapshot_for(
            self.backend.as_ref(),
            &self.profile_hint(),
            self.model.clone(),
            self.backend.reasoning_effort().map(str::to_owned),
            descriptor.as_ref(),
        )
    }

    pub fn phase(&self) -> AgentPhase {
        self.phase
    }

    pub fn active_turn_id(&self) -> Option<&str> {
        self.active_turn_id.as_deref()
    }

    pub fn set_model(&mut self, model: Option<String>) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        self.connection_change_fence()
            .map_err(|_| AgentError::NotIdle)?;
        self.backend.validate_model(model.as_deref())?;
        self.backend
            .validate_history_model(&self.selected_history()?, model.as_deref())?;
        let descriptor = self.backend.model_descriptor(model.as_deref())?;
        let selected = model.or_else(|| self.backend.model().map(str::to_owned));
        if let Some(descriptor) = &descriptor {
            let snapshot = Self::selection_snapshot_for(
                self.backend.as_ref(),
                &self.profile_hint(),
                selected.clone(),
                self.backend.reasoning_effort().map(str::to_owned),
                Some(descriptor),
            )?;
            self.append_coalesced_metadata_event(snapshot.event())?;
        }
        self.model = selected;
        Ok(())
    }

    /// The profile this agent is currently connected to, when it has one.
    /// Recorded in the selection event so a reader can tell a same-profile
    /// model change from a connection change.
    pub(super) fn profile_hint(&self) -> String {
        self.backend
            .connection_snapshot(self.model.as_deref())
            .ok()
            .flatten()
            .map_or_else(String::new, |snapshot| snapshot.profile)
    }

    /// Sequence of the last durable selection event, or 0 when this session has
    /// never selected a connection.
    ///
    /// This is the session's own selection revision.  It is not the
    /// configuration revision and not a credential revision: an OAuth refresh
    /// advances the credential without moving a selection, and editing the
    /// configuration does not either.
    pub fn selection_revision(&self) -> u64 {
        self.session
            .records()
            .iter()
            .rev()
            .find(|record| {
                record.kind == "event" && record.value()["event"]["type"] == "model_selected"
            })
            .map_or(0, |record| record.sequence)
    }

    /// Change only this owner's model, retaining its backend and effort.
    pub fn select_model(
        &mut self,
        model: String,
        expected_selection_revision: u64,
    ) -> Result<ConnectionSelectionOutcome, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        let reject =
            |code, detail: String| Ok(ConnectionSelectionOutcome::Rejected { code, detail });
        if self.phase != AgentPhase::Idle {
            return reject(
                ConnectionRejectCode::ConnectionBusy,
                "the owner is running a turn".into(),
            );
        }
        if let Err(detail) = self.connection_change_fence() {
            return reject(ConnectionRejectCode::ConnectionBusy, detail);
        }
        if expected_selection_revision != self.selection_revision() {
            return reject(
                ConnectionRejectCode::ConnectionStale,
                "the selection revision changed".into(),
            );
        }
        if let Err(error) = self.backend.validate_model(Some(&model)) {
            return reject(ConnectionRejectCode::ConnectionInvalid, error.to_string());
        }
        if let Err(error) = self
            .backend
            .validate_history_model(&self.selected_history()?, Some(&model))
        {
            return reject(ConnectionRejectCode::ConnectionInvalid, error.to_string());
        }
        let descriptor = match self.backend.model_descriptor(Some(&model)) {
            Ok(Some(descriptor)) => descriptor,
            Ok(None) => {
                return reject(
                    ConnectionRejectCode::ConnectionInvalid,
                    "model selection requires a registry-bound provider".into(),
                );
            }
            Err(error) => {
                return reject(ConnectionRejectCode::ConnectionInvalid, error.to_string());
            }
        };
        let snapshot = Self::selection_snapshot_for(
            self.backend.as_ref(),
            &self.profile_hint(),
            Some(model),
            self.backend.reasoning_effort().map(str::to_owned),
            Some(&descriptor),
        )?;
        self.session.append_event(snapshot.event())?;
        self.model = snapshot.model.clone();
        Ok(ConnectionSelectionOutcome::Applied {
            selection_revision: self.selection_revision(),
            snapshot: Box::new(snapshot),
        })
    }

    /// Everything that must be settled before the running connection may
    /// change.
    ///
    /// `phase == Idle` is not enough on its own: the host can hold queued input
    /// that has not taken the lock, staged or active attachments, an approval
    /// the user is looking at, an admitted worker operation, or an operation
    /// whose journal outcome is still unknown.  Swapping the account under any
    /// of those would change the backend out from under work that is already
    /// accounted for.
    fn connection_change_fence(&self) -> Result<(), String> {
        if !self.pending_attachments.is_empty() {
            return Err("staged attachments must be sent or cleared first".into());
        }
        if !self.active_attachments.is_empty() {
            return Err("a turn with attachments is still in flight".into());
        }
        if let Some(tools) = &self.tools
            && tools.approval.has_pending()
        {
            return Err("an approval is still awaiting a decision".into());
        }
        if self.worker_admission_operation.is_some() {
            return Err("an admitted worker operation has not settled".into());
        }
        if !self.session.operation_recovery().is_empty() {
            return Err(
                "an operation outcome is unknown; resolve it before changing the connection".into(),
            );
        }
        let queue = crate::input_queue::InputQueue::recover(&self.session, Default::default())
            .map_err(|error| error.to_string())?;
        if queue.has_pending() {
            return Err("queued input is still pending".into());
        }
        // A submitted ticket has not taken the owner lock yet, so `Idle` alone
        // does not mean nothing is scheduled against the running connection.
        if self.input_port.has_pending() || self.input_port.is_preparing() {
            return Err("host input is queued but not yet serviced".into());
        }
        Ok(())
    }

    /// Atomically replace the connection, model, and reasoning effort.
    ///
    /// The order is the contract: every fence and validation runs first, then
    /// one durable selection event is appended, and only then is the swap done.
    /// After the event is durable nothing below it can fail, so a reader that
    /// recovers from the journal and one that stayed in memory agree.  A
    /// rejection — including a fence rejection — leaves the running backend,
    /// model, journal and UI exactly as they were.
    pub fn select_connection(
        &mut self,
        selection: ConnectionSelection,
    ) -> Result<ConnectionSelectionOutcome, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        let reject = |code: ConnectionRejectCode, detail: &str| {
            Ok(ConnectionSelectionOutcome::Rejected {
                code,
                detail: detail.to_owned(),
            })
        };
        // A selection is scoped to one owner.  It is never broadcast to another
        // owner, project, or worker.
        if selection.owner_id != self.owner_label {
            return reject(
                ConnectionRejectCode::OwnerMismatch,
                "the selection names a different owner",
            );
        }
        if self.phase != AgentPhase::Idle {
            return reject(
                ConnectionRejectCode::ConnectionBusy,
                "the owner is running a turn",
            );
        }
        if let Err(detail) = self.connection_change_fence() {
            return reject(ConnectionRejectCode::ConnectionBusy, &detail);
        }
        // Re-checked inside the fence: the caller planned against this revision
        // and may have been overtaken while it prepared the candidate.
        let current = self.selection_revision();
        if let Some(expected) = selection.expected_selection_revision
            && expected != current
        {
            return reject(
                ConnectionRejectCode::ConnectionStale,
                "the selection revision changed while the candidate was prepared",
            );
        }
        // Prepare: validate the candidate against the session's own history
        // before anything is written.
        let model = selection.model.clone();
        if let Err(error) = selection.backend.validate_model(model.as_deref()) {
            return reject(ConnectionRejectCode::ConnectionInvalid, &error.to_string());
        }
        let history = self.selected_history()?;
        if let Err(error) = selection
            .backend
            .validate_history_model(&history, model.as_deref())
        {
            return reject(ConnectionRejectCode::ConnectionInvalid, &error.to_string());
        }
        // A candidate that cannot describe the requested model is a rejection,
        // not an internal error: nothing has been written yet and the running
        // connection stays exactly as it was.
        let descriptor = match selection.backend.model_descriptor(model.as_deref()) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                return reject(ConnectionRejectCode::ConnectionInvalid, &error.to_string());
            }
        };
        let snapshot = Self::selection_snapshot_for(
            selection.backend.as_ref(),
            &selection.profile,
            model,
            selection.backend.reasoning_effort().map(str::to_owned),
            descriptor.as_ref(),
        )?;
        // Durable first.  A failed append leaves the old connection running and
        // the journal unchanged.
        self.session.append_event(snapshot.event())?;
        let selection_revision = self.selection_revision();
        // Infallible swap: no fallible operation may sit below the event.
        self.backend = selection.backend;
        self.model = snapshot.model.clone();
        self.backend
            .commit_reasoning_effort(snapshot.reasoning_effort.clone());
        Ok(ConnectionSelectionOutcome::Applied {
            selection_revision,
            snapshot: Box::new(snapshot),
        })
    }

    /// Build the selection event for a backend.
    ///
    /// A model-only change inside a profile still writes a complete snapshot,
    /// so a reader never has to combine two events to know what was selected.
    pub(super) fn selection_snapshot_for(
        backend: &dyn Backend,
        profile_hint: &str,
        model: Option<String>,
        effort: Option<String>,
        descriptor: Option<&crate::providers::registry::ModelDescriptor>,
    ) -> Result<SelectionSnapshotV1, AgentError> {
        let connection = backend.connection_snapshot(model.as_deref())?;
        let (
            profile,
            provider,
            protocol,
            auth_kind,
            credential_ref,
            identity_scope,
            route_digest,
            definition_version,
            config_revision,
        ) = match connection {
            Some(connection) => (
                connection.profile,
                connection.provider,
                connection.protocol,
                connection.auth_kind,
                connection.credential_ref,
                connection.identity_scope,
                connection.route_digest,
                connection.definition_version,
                connection.config_revision,
            ),
            // A backend that is not connection bound (legacy or a test
            // backend) is recorded as such rather than given a invented
            // profile.
            None => (
                profile_hint.to_owned(),
                String::new(),
                String::new(),
                "legacy".into(),
                None,
                String::new(),
                String::new(),
                0,
                0,
            ),
        };
        Ok(SelectionSnapshotV1 {
            selection_version: SelectionSnapshotV1::VERSION,
            model,
            descriptor: descriptor
                .map(|descriptor| serde_json::to_value(descriptor).unwrap_or(Value::Null)),
            digest: descriptor.map(|descriptor| descriptor.digest()),
            reasoning_effort: effort,
            profile,
            provider,
            protocol,
            auth_kind,
            credential_ref,
            identity_scope,
            route_digest,
            definition_version,
            config_revision,
        })
    }

    /// None restores the provider default (omits the field); Some("none") is
    /// a distinct explicit level and is legal only when listed by the model.
    pub fn set_reasoning_effort(&mut self, effort: Option<String>) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        self.connection_change_fence()
            .map_err(|_| AgentError::NotIdle)?;
        self.backend
            .validate_reasoning_effort(self.model.as_deref(), effort.as_deref())?;
        let descriptor = self
            .backend
            .model_descriptor(self.model.as_deref())?
            .ok_or_else(|| {
                AgentError::InvalidTurn("reasoning settings require a model registry".into())
            })?;
        let snapshot = Self::selection_snapshot_for(
            self.backend.as_ref(),
            &self.profile_hint(),
            self.model.clone(),
            effort.clone(),
            Some(&descriptor),
        )?;
        self.append_coalesced_metadata_event(snapshot.event())?;
        self.backend.commit_reasoning_effort(effort);
        Ok(())
    }

    pub fn reasoning_effort(&self) -> Option<&str> {
        self.backend.reasoning_effort()
    }

    pub fn reasoning_choices(&self) -> Result<Vec<Option<String>>, AgentError> {
        let Some(descriptor) = self.backend.model_descriptor(self.model.as_deref())? else {
            return Ok(Vec::new());
        };
        let mut choices = Vec::new();
        if self
            .backend
            .validate_reasoning_effort(self.model.as_deref(), None)
            .is_ok()
        {
            choices.push(None);
        }
        for level in descriptor.reasoning_levels {
            let value = serde_json::to_value(level)
                .map_err(|error| AgentError::InvalidTurn(error.to_string()))?;
            if let Some(effort) = value.as_str()
                && self
                    .backend
                    .validate_reasoning_effort(self.model.as_deref(), Some(effort))
                    .is_ok()
            {
                choices.push(Some(effort.to_owned()));
            }
        }
        Ok(choices)
    }

    pub fn select_reasoning(
        &mut self,
        effort: Option<String>,
        expected_selection_revision: u64,
    ) -> Result<ConnectionSelectionOutcome, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        let reject =
            |code, detail: String| Ok(ConnectionSelectionOutcome::Rejected { code, detail });
        if self.phase != AgentPhase::Idle {
            return reject(
                ConnectionRejectCode::ConnectionBusy,
                "the owner is running a turn".into(),
            );
        }
        if let Err(detail) = self.connection_change_fence() {
            return reject(ConnectionRejectCode::ConnectionBusy, detail);
        }
        if expected_selection_revision != self.selection_revision() {
            return reject(
                ConnectionRejectCode::ConnectionStale,
                "the selection revision changed".into(),
            );
        }
        if let Err(error) = self
            .backend
            .validate_reasoning_effort(self.model.as_deref(), effort.as_deref())
        {
            return reject(ConnectionRejectCode::ConnectionInvalid, error.to_string());
        }
        let descriptor = self
            .backend
            .model_descriptor(self.model.as_deref())?
            .ok_or_else(|| {
                AgentError::InvalidTurn("reasoning settings require a model registry".into())
            })?;
        let snapshot = Self::selection_snapshot_for(
            self.backend.as_ref(),
            &self.profile_hint(),
            self.model.clone(),
            effort.clone(),
            Some(&descriptor),
        )?;
        self.session.append_event(snapshot.event())?;
        self.backend.commit_reasoning_effort(effort);
        Ok(ConnectionSelectionOutcome::Applied {
            selection_revision: self.selection_revision(),
            snapshot: Box::new(snapshot),
        })
    }

    pub(super) fn selected_model_for_session(
        &self,
        session: &SessionStore,
    ) -> Result<SavedSelection, AgentError> {
        if self.backend.model_descriptor(None)?.is_none() {
            self.backend.validate_history_model(
                &session.selected_tree_turns(&|| false)?,
                self.model.as_deref(),
            )?;
            return Ok(SavedSelection {
                model: self.model.clone(),
                effort: self.backend.reasoning_effort().map(str::to_owned),
                connection: None,
                drifted: false,
            });
        }
        let saved = session.records().iter().rev().find_map(|record| {
            let event = record.value().get("event")?.clone();
            (record.kind == "event" && event["type"] == "model_selected").then_some(event)
        });
        let Some(saved) = saved else {
            self.backend.validate_history_model(
                &session.selected_tree_turns(&|| false)?,
                self.backend.model(),
            )?;
            return Ok(SavedSelection {
                model: self.backend.model().map(str::to_owned),
                effort: self.backend.reasoning_effort().map(str::to_owned),
                connection: None,
                drifted: false,
            });
        };
        let selected = saved["model"]
            .as_str()
            .ok_or_else(|| AgentError::InvalidTurn("invalid saved model identity".into()))?;
        let effort = match saved.get("reasoning_effort") {
            Some(Value::Null) => None,
            Some(Value::String(effort)) => Some(effort.clone()),
            Some(_) => {
                return Err(AgentError::InvalidTurn(
                    "invalid saved reasoning effort".into(),
                ));
            }
            None => self.backend.reasoning_effort().map(str::to_owned),
        };
        self.backend
            .validate_reasoning_effort(Some(selected), effort.as_deref())?;
        let descriptor = self
            .backend
            .model_descriptor(Some(selected))?
            .ok_or_else(|| AgentError::InvalidTurn("saved model requires a registry".into()))?;
        // Registry metadata legitimately drifts as the catalogue evolves; the
        // budget and capability checks here already run against the current
        // descriptor, so a stale digest is adopted rather than fatal.
        let drifted = saved["digest"].as_str() != Some(descriptor.digest().as_str());
        self.backend
            .validate_history_model(&session.selected_tree_turns(&|| false)?, Some(selected))?;
        // The connection fields are advisory for an event written before they
        // existed; `serde(default)` makes such an event parse with no claim.
        let connection = serde_json::from_value::<SelectionSnapshotV1>(saved.clone()).ok();
        Ok(SavedSelection {
            model: Some(selected.into()),
            effort,
            connection,
            drifted,
        })
    }

    pub fn restore_model_selection(&mut self) -> Result<(), AgentError> {
        let saved = self.selected_model_for_session(&self.session)?;
        self.require_same_connection(&saved.connection)?;
        let drifted = saved.drifted;
        self.model = saved.model;
        self.backend.commit_reasoning_effort(saved.effort);
        if drifted {
            Self::record_selection_adoption(
                self.backend.as_ref(),
                &mut self.session,
                self.model.clone(),
                self.backend.reasoning_effort().map(str::to_owned),
            )?;
        }
        Ok(())
    }

    /// Record that a drifted saved selection was adopted under the current
    /// descriptor, so the next load no longer sees a digest mismatch.
    pub(super) fn record_selection_adoption(
        backend: &dyn Backend,
        session: &mut SessionStore,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<(), AgentError> {
        let Some(descriptor) = backend.model_descriptor(model.as_deref())? else {
            return Ok(());
        };
        let profile = backend
            .connection_snapshot(model.as_deref())
            .ok()
            .flatten()
            .map_or_else(String::new, |connection| connection.profile);
        let snapshot =
            Self::selection_snapshot_for(backend, &profile, model, effort, Some(&descriptor))?;
        session.append_event(snapshot.event())?;
        Ok(())
    }

    /// Refuse to restore a saved model onto a connection the journal did not
    /// record.
    ///
    /// This is deliberately a visible failure rather than a silent fallback to
    /// the current default profile: restoring a model chosen for one account
    /// onto another would send the session's history to the wrong service
    /// without saying so.  An event written before the connection fields
    /// existed carries no claim and is accepted.
    pub(super) fn require_same_connection(
        &self,
        saved: &Option<SelectionSnapshotV1>,
    ) -> Result<(), AgentError> {
        let Some(saved) = saved else {
            return Ok(());
        };
        let current = self.backend.connection_snapshot(self.model.as_deref())?;
        let profile = current
            .as_ref()
            .map_or_else(String::new, |snapshot| snapshot.profile.clone());
        if !saved.profile.is_empty() && !profile.is_empty() && saved.profile != profile {
            return Err(AgentError::InvalidTurn(format!(
                "this session was selected on profile `{}` but the connection serves `{profile}`; explicitly select the connection to adopt it",
                saved.profile
            )));
        }
        let credential = current
            .as_ref()
            .and_then(|snapshot| snapshot.credential_ref.clone());
        if let (Some(saved), Some(credential)) = (saved.credential_ref.as_ref(), credential)
            && *saved != credential
        {
            return Err(AgentError::InvalidTurn(
                "this session was selected on a different credential; explicitly select the connection to adopt it"
                    .into(),
            ));
        }
        Ok(())
    }

    pub fn model_status(&self) -> Result<Value, AgentError> {
        let active = self.backend.model_descriptor(self.model.as_deref())?;
        Ok(serde_json::json!({
            "model": self.model.as_deref().or_else(|| self.backend.model()),
            "active": active, "capabilities": self.backend.model_capabilities(self.model.as_deref())?,
            "budget": self.context_budget(), "catalog": self.backend.model_catalog(),
            "registry_bound": active.is_some(), "reasoning_effort": self.backend.reasoning_effort(),
        }))
    }

    /// Per-zone model overrides currently held by this agent (ZS1-152).
    pub fn zone_models(&self) -> &crate::view_model::ZoneModels {
        &self.zone_models
    }

    /// Effective model for a TUI zone: an explicit discussion/arch override
    /// wins, otherwise the agent's active model is used. The worker pool always
    /// uses the active model.
    pub fn zone_model(&self, zone: crate::view_model::Zone) -> Option<&str> {
        self.zone_models.effective(zone, self.model.as_deref())
    }

    /// Replace the model selection for one model-selecting zone (ZS1-152).
    ///
    /// This never changes the agent's active/global model and never changes the
    /// worker pool. `None` clears the override so the zone falls back to the
    /// active model. The backend must accept the identity and the owner must be
    /// idle, so a rejection leaves both the agent and its journal untouched.
    pub fn set_zone_model(
        &mut self,
        zone: crate::view_model::Zone,
        model: Option<String>,
    ) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase == AgentPhase::Running {
            return Err(AgentError::NotIdle);
        }
        if !zone.selects_model() {
            return Err(AgentError::InvalidTurn(
                "the worker pool does not select its own model".into(),
            ));
        }
        if let Some(model) = model.as_deref() {
            self.backend.validate_model(Some(model))?;
        }
        let mut next = self.zone_models.clone();
        next.set(zone, model)
            .map_err(|error| AgentError::InvalidTurn(error.to_string()))?;
        self.zone_models = next;
        Ok(())
    }

    pub fn snapshot(&self) -> AgentSnapshot {
        AgentSnapshot {
            session: self.session.summary(),
            phase: self.phase,
            active_turn_id: self.active_turn_id.clone(),
            backend: self.backend.name().to_owned(),
            model: self.model.clone(),
            last_error: self.last_error.clone(),
        }
    }

    /// Alias used by the TUI and lightweight embedders for a single
    /// synchronous prompt.  It intentionally goes through the same typed
    /// admission path as headless mode.
    pub fn process_sync(
        &mut self,
        message: impl Into<String>,
    ) -> Result<ProcessResult, AgentError> {
        self.process(TurnInputRequest::new(message))
    }

    /// Number of events buffered since the last `take_events` drain.
    pub fn buffered_event_count(&self) -> usize {
        self.events.len()
    }

    pub fn take_events(&mut self) -> Vec<AgentEvent> {
        std::mem::take(&mut self.events)
    }
}

#[cfg(test)]
mod selection_coalesce_tests {
    use super::*;
    use crate::session::journal_fsync_count;

    #[test]
    fn duplicate_non_security_metadata_appends_coalesce_without_extra_fsync() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionStore::open(dir.path().join("coalesce.jsonl")).unwrap();
        let mut agent = Agent::with_echo(session);
        let event = serde_json::json!({
            "type": "metadata_probe",
            "value": "unchanged",
        });
        assert!(
            agent
                .append_coalesced_metadata_event(event.clone())
                .unwrap()
        );
        let after_first = journal_fsync_count();
        assert!(!agent.append_coalesced_metadata_event(event).unwrap());
        assert_eq!(journal_fsync_count(), after_first);
        let changed = serde_json::json!({
            "type": "metadata_probe",
            "value": "updated",
        });
        assert!(agent.append_coalesced_metadata_event(changed).unwrap());
        assert!(journal_fsync_count() > after_first);
    }
}
