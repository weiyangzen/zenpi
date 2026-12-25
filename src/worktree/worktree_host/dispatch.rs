//! Remote & local worktree lane dispatch, quota reservation, cancellation, and listings.

use std::sync::Arc;

use serde_json::{Value, json};

use super::{Lane, LocalCancelReport, Runner, WorktreeHost};
use crate::remote::{
    auth::{AuthenticatedDevice, DeviceRegistry},
    host_adapter::HostAdapter,
    protocol::{Envelope, ErrorCode, Message, Operation},
};
use crate::worktree::{
    worker, worker_admission, worker_progress, worker_progress::WorkerProgress,
    worktree_runner::WorkerPrompt,
};
use crate::{project_workspace::ProjectOwnerPool, runtime::RuntimeConfig};

impl WorktreeHost {
    pub fn status_page(
        &self,
        pool: &ProjectOwnerPool,
        registry: &DeviceRegistry,
        device: &AuthenticatedDevice,
        request: &Envelope,
    ) -> Option<Envelope> {
        let Message::Request {
            operation: Operation::WorkspaceList,
            arguments,
        } = &request.payload
        else {
            return None;
        };
        arguments.get("view")?;
        let result = (|| {
            if request.validate().is_err()
                || request.id.is_none()
                || request.required_owner.is_some()
                || request.expected_revision.is_some()
                || request.turn_id.is_some()
                || request.sequence.is_some()
            {
                return Err(ErrorCode::InvalidRequest);
            }
            let args = arguments.as_object().ok_or(ErrorCode::InvalidRequest)?;
            if args.len() != 3
                || args["view"] != "worker_status"
                || !args.contains_key("offset")
                || !args.contains_key("digest")
            {
                return Err(ErrorCode::InvalidRequest);
            }
            let offset = args["offset"]
                .as_u64()
                .filter(|n| *n <= 4096)
                .ok_or(ErrorCode::InvalidRequest)? as usize;
            let digest = if args["digest"].is_null() {
                None
            } else {
                Some(
                    args["digest"]
                        .as_str()
                        .filter(|s| {
                            s.len() == 64
                                && s.bytes()
                                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                        })
                        .ok_or(ErrorCode::InvalidRequest)?,
                )
            };
            if offset > 0 && digest.is_none() {
                return Err(ErrorCode::InvalidRequest);
            }
            let project = request
                .project_id
                .as_deref()
                .ok_or(ErrorCode::InvalidRequest)?;
            registry.with_authorized_projects(device, &[project], Operation::WorkspaceList, |_| {
                let context = pool.context(project).ok_or(ErrorCode::InvalidRequest)?;
                if request.session_id.as_deref() != Some(context.session_id.as_str()) { return Err(ErrorCode::OwnerMismatch); }
                let owner = pool.owner(project).ok_or(ErrorCode::InvalidRequest)?;
                let master = owner.try_lock().map_err(|_| ErrorCode::Busy)?;
                if master.session().session_id() != context.session_id { return Err(ErrorCode::OwnerMismatch); }
                drop(master);
                let mut values = Vec::new();
                for lane in self.lanes.values().filter(|lane| lane.runner.scope().0 == project && lane.runner.scope().1 == context.session_id) {
                    if let Value::Array(statuses) = lane.progress.paged_listing(pool, device.id(), project) { values.extend(statuses); }
                }
                if let Value::Array(statuses) = worker_progress::durable_listing(pool, device.id(), project, 4097)? { values.extend(statuses); }
                let mut seen = std::collections::BTreeSet::new();
                values.retain(|value| seen.insert(value["request_id"].as_str().unwrap_or_default().to_owned()));
                if values.len() > 4096 { return Err(ErrorCode::ResourceLimit); }
                values.sort_by_key(|value| (value["runtime_active"] != true, value["request_id"].as_str().unwrap_or_default().to_owned()));
                // Only stable task identity/outcome fields participate; streamed previews never churn page cursors.
                let values = values.into_iter().map(|value| {
                    let mut out = serde_json::Map::new();
                    for field in ["request_id", "project_id", "session_id", "subtab_id", "state", "failure_code", "runtime_active"] {
                        if let Some(value) = value.get(field) { out.insert(field.into(), value.clone()); }
                    }
                    Value::Object(out)
                }).collect::<Vec<_>>();
                use sha2::{Digest, Sha256};
                let actual = format!("{:x}", Sha256::digest(serde_json::to_vec(&values).map_err(|_| ErrorCode::InternalError)?));
                if digest.is_some_and(|expected| expected != actual) { return Err(ErrorCode::RevisionConflict); }
                if offset > values.len() { return Err(ErrorCode::InvalidRequest); }
                let end = (offset + 16).min(values.len());
                Ok(json!({"project_id":project,"session_id":context.session_id,"digest":actual,"offset":offset,"next_offset":end,
                    "total_tasks":values.len(),"has_more":end < values.len(),"tasks":&values[offset..end]}))
            }).map_err(|error| error.remote_code())?
        })();
        Some(match result {
            Ok(result) => {
                let mut response = Envelope::new(
                    crate::remote::protocol::Channel::Control,
                    Message::Response { result },
                );
                response.id = request.id.clone();
                response.project_id = request.project_id.clone();
                response.session_id = request.session_id.clone();
                response.execution_state = Some(crate::remote::protocol::ExecutionState::Succeeded);
                response
            }
            Err(code) => HostAdapter::failure(request, code),
        })
    }

    /// Live-lane quota writes settle only under the requesting device's
    /// current revoke lock. Ordinary idle writes use the shared subtab path.
    pub fn dispatch_quota(
        &mut self,
        pool: &mut ProjectOwnerPool,
        registry: &DeviceRegistry,
        device: &AuthenticatedDevice,
        request: &Envelope,
        master_busy: bool,
    ) -> Option<Envelope> {
        use crate::remote::protocol::{Channel, ExecutionState};
        use sha2::{Digest, Sha256};
        let Message::Request {
            operation: Operation::SetConcurrency,
            arguments,
        } = &request.payload
        else {
            return None;
        };
        let project = request.project_id.as_deref()?;
        let tab = arguments.get("subtab_id").and_then(Value::as_str)?;
        let lane = self.lanes.get_mut(&(project.into(), tab.into()))?;
        let result = (|| {
            if request.validate().is_err()
                || request.turn_id.is_some()
                || request.sequence.is_some()
            {
                return Err(ErrorCode::InvalidRequest);
            }
            let id = request.id.as_deref().ok_or(ErrorCode::InvalidRequest)?;
            let fingerprint = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(request).map_err(|_| ErrorCode::InternalError)?)
            );
            registry
                .with_authorized_projects(
                    device,
                    &[project],
                    Operation::SetConcurrency,
                    |authorization| {
                        authorization
                            .authorize(project, Operation::Inspect)
                            .map_err(|_| ErrorCode::Unauthorized)?;
                        if let Some(value) =
                            pool.workspace_receipt(device.id(), id, &fingerprint)?
                        {
                            if !value.is_null() {
                                return Ok(value);
                            }
                            // A reservation restored from disk without this original
                            // runtime receipt is never automatically reapplied.
                            if !lane
                                .runner
                                .pending_quota_matches(device.id(), id, &fingerprint)
                            {
                                return Ok(Value::Null);
                            }
                            return Ok(lane
                                .runner
                                .poll_reserved_quota(pool)
                                .ok()
                                .flatten()
                                .unwrap_or(Value::Null));
                        }
                        if master_busy
                            || lane.runner.quota_change_pending()
                            || pool.quota_intent_pending()
                        {
                            return Err(ErrorCode::Busy);
                        }
                        if request.required_owner.as_deref() != Some(pool.workspace_owner()) {
                            return Err(ErrorCode::OwnerMismatch);
                        }
                        if request.expected_revision != Some(pool.workspace_revision()) {
                            return Err(ErrorCode::RevisionConflict);
                        }
                        if request.session_id.as_deref() != Some(lane.runner.scope().1)
                            || pool
                                .context(project)
                                .map(|context| context.session_id.as_str())
                                != request.session_id.as_deref()
                        {
                            return Err(ErrorCode::OwnerMismatch);
                        }
                        let args = arguments.as_object().ok_or(ErrorCode::InvalidRequest)?;
                        if args.len() != 3
                            || !["subtab_id", "subtab_revision", "concurrency"]
                                .iter()
                                .all(|key| args.contains_key(*key))
                        {
                            return Err(ErrorCode::InvalidRequest);
                        }
                        let revision = args["subtab_revision"]
                            .as_u64()
                            .ok_or(ErrorCode::InvalidRequest)?;
                        let limit = args["concurrency"]
                            .as_u64()
                            .filter(|value| (1..=64).contains(value))
                            .ok_or(ErrorCode::InvalidRequest)?
                            as u16;
                        let before = pool
                            .subtab_state(project)
                            .map_err(|_| ErrorCode::InvalidRequest)?;
                        lane.runner
                            .refresh_unchanged_scope(pool)
                            .map_err(|_| ErrorCode::RevisionConflict)?;
                        if before.revision != revision || lane.runner.scope().3 != revision {
                            return Err(ErrorCode::RevisionConflict);
                        }
                        if limit > lane.runner.quota()
                            && !pool
                                .worker_capacity_available(project, tab, lane.runner.quota(), limit)
                                .map_err(|_| ErrorCode::InternalError)?
                        {
                            return Err(ErrorCode::ResourceLimit);
                        }
                        let mut candidate = before
                            .set_concurrency(tab, limit)
                            .map_err(|_| ErrorCode::InvalidRequest)?;
                        candidate.revision = before
                            .revision
                            .checked_add(1)
                            .ok_or(ErrorCode::ResourceLimit)?;
                        let master = pool.owner(project).ok_or(ErrorCode::InvalidRequest)?;
                        let guard = master.try_lock().map_err(|_| ErrorCode::Busy)?;
                        if !worker::WorkerOwner::idle(&guard) {
                            return Err(ErrorCode::Busy);
                        }
                        pool.reserve_remote_quota(device.id(), request, &fingerprint, &candidate)
                            .map_err(|_| ErrorCode::InternalError)?;
                        drop(guard);
                        if lane
                            .runner
                            .begin_reserved_quota(pool, device.id(), id, &fingerprint)
                            .is_err()
                        {
                            return Ok(Value::Null);
                        }
                        Ok(lane
                            .runner
                            .poll_reserved_quota(pool)
                            .ok()
                            .flatten()
                            .unwrap_or(Value::Null))
                    },
                )
                .map_err(|error| error.remote_code())?
        })();
        Some(match result {
            Ok(value) => {
                let unknown = value.is_null();
                let mut response =
                    Envelope::new(Channel::Control, Message::Response { result: value });
                response.id = request.id.clone();
                response.project_id = request.project_id.clone();
                response.execution_state = Some(if unknown {
                    ExecutionState::UnknownOutcome
                } else {
                    ExecutionState::Succeeded
                });
                response
            }
            Err(code) => HostAdapter::failure(request, code),
        })
    }

    pub fn dispatch_prompt(
        &mut self,
        pool: &mut ProjectOwnerPool,
        registry: &DeviceRegistry,
        device: &AuthenticatedDevice,
        request: &Envelope,
        master_busy: bool,
    ) -> Envelope {
        let Message::Request { arguments, .. } = &request.payload else {
            return HostAdapter::failure(request, ErrorCode::InvalidRequest);
        };
        let Some(project) = request.project_id.as_deref() else {
            return HostAdapter::failure(request, ErrorCode::InvalidRequest);
        };
        let Some(tab) = arguments.get("subtab_id").and_then(Value::as_str) else {
            return HostAdapter::failure(request, ErrorCode::InvalidRequest);
        };
        let key = (project.to_owned(), tab.to_owned());
        if let Some(lane) = self.lanes.get_mut(&key) {
            if !lane.runner.quota_change_pending() {
                let _ = lane.runner.refresh_unchanged_scope(pool);
            }
            let may_submit = lane
                .progress
                .matches_scope(lane.runner.scope(), lane.runner.instance())
                && !lane.progress.is_full()
                && !lane.runner.quota_change_pending();
            return worker_admission::dispatch_scoped(
                pool,
                registry,
                device,
                request,
                (lane.runner.scope(), lane.runner.configured_quota()),
                may_submit,
                |_, text| {
                    let job = lane
                        .runner
                        .try_submit(WorkerPrompt {
                            text,
                            request: request.clone(),
                            device: device.id().to_owned(),
                        })
                        .map_err(|_| ErrorCode::Busy)?;
                    assert!(
                        lane.progress
                            .bind_scope(lane.runner.scope(), lane.runner.instance())
                    );
                    lane.progress
                        .track(job, request.clone(), device.id().to_owned());
                    Ok(job)
                },
            );
        }
        worker_admission::dispatch_managed(
            pool,
            registry,
            device,
            request,
            !master_busy && self.lanes.len() < 64,
            |pool, text| {
                let live = Arc::new(crate::remote::live_text::LivePromptText::default());
                let runner = Runner::spawn_observed_prompts(
                    pool,
                    project,
                    tab,
                    RuntimeConfig::default(),
                    live.clone(),
                )
                .map_err(|_| ErrorCode::Busy)?;
                let job = match runner.try_submit(WorkerPrompt {
                    text,
                    request: request.clone(),
                    device: device.id().to_owned(),
                }) {
                    Ok(job) => job,
                    Err(_) => {
                        let _ = runner.shutdown_and_join();
                        return Err(ErrorCode::Busy);
                    }
                };
                let mut progress = WorkerProgress::default();
                assert!(progress.bind_scope(runner.scope(), runner.instance()));
                progress.track(job, request.clone(), device.id().to_owned());
                self.lanes.insert(
                    key,
                    Lane {
                        runner,
                        progress,
                        live,
                    },
                );
                Ok(job)
            },
        )
    }

    /// Local desktop authority targets only live jobs in the selected host subtab.
    /// Admission is not terminal evidence: ordinary polling retains ownership until exit.
    pub fn cancel_local(
        &self,
        pool: &ProjectOwnerPool,
        project: &str,
        subtab: &str,
    ) -> Result<LocalCancelReport, ErrorCode> {
        let context = pool.context(project).ok_or(ErrorCode::InvalidRequest)?;
        let state = pool
            .subtab_state(project)
            .map_err(|_| ErrorCode::InvalidRequest)?;
        if !state.tabs.iter().any(|tab| tab.id == subtab) {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut report = LocalCancelReport::default();
        let Some(lane) = self.lanes.get(&(project.into(), subtab.into())) else {
            return Ok(report);
        };
        let scope = lane.runner.scope();
        if scope.0 != project
            || scope.1 != context.session_id
            || scope.2 != subtab
            || scope.3 > state.revision
            || !lane.progress.matches_scope(scope, lane.runner.instance())
        {
            return Err(ErrorCode::OwnerMismatch);
        }
        for job in lane.progress.active_jobs() {
            match lane.runner.try_cancel(job) {
                Ok(()) => report.requested += 1,
                Err(_) => report.deferred += 1,
            }
        }
        Ok(report)
    }

    pub fn local_status(
        &self,
        pool: &ProjectOwnerPool,
        project: &str,
        subtab: &str,
    ) -> Result<Vec<worker_progress::LocalTaskStatus>, ErrorCode> {
        let context = pool.context(project).ok_or(ErrorCode::InvalidRequest)?;
        let tabs = pool
            .subtab_state(project)
            .map_err(|_| ErrorCode::InvalidRequest)?;
        if !tabs.tabs.iter().any(|tab| tab.id == subtab) {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut values = Vec::new();
        if let Some(lane) = self.lanes.get(&(project.into(), subtab.into())) {
            if lane.runner.scope().1 != context.session_id
                || !lane
                    .progress
                    .matches_scope(lane.runner.scope(), lane.runner.instance())
            {
                return Err(ErrorCode::OwnerMismatch);
            }
            values = lane
                .progress
                .local_status(project, &context.session_id, subtab);
        }
        // Do not invent an empty/successful durable view when the master is contended.
        let durable = worker_progress::local_durable_status(pool, project, subtab)?;
        let mut seen = values
            .iter()
            .map(|value| (value.device.clone(), value.request.clone()))
            .collect::<std::collections::BTreeSet<_>>();
        values.extend(
            durable
                .into_iter()
                .filter(|value| seen.insert((value.device.clone(), value.request.clone()))),
        );
        values.truncate(worker_progress::LOCAL_STATUS_LIMIT);
        Ok(values)
    }

    pub fn cancel(
        &self,
        pool: &mut ProjectOwnerPool,
        registry: &DeviceRegistry,
        device: &AuthenticatedDevice,
        request: &Envelope,
    ) -> Option<Envelope> {
        let lane = self
            .lanes
            .values()
            .find(|lane| lane.progress.has_target(request, Some(device.id())))
            .or_else(|| {
                self.lanes
                    .values()
                    .find(|lane| lane.progress.has_target(request, None))
            })?;
        Some(
            lane.progress
                .cancel(pool, registry, device, request, &lane.runner),
        )
    }

    pub fn listing(&self, pool: &ProjectOwnerPool, device: &str, project: &str) -> Value {
        let mut values = Vec::new();
        for lane in self
            .lanes
            .values()
            .filter(|lane| lane.runner.scope().0 == project)
        {
            if let Value::Array(live) = lane.progress.live_listing(pool, device, project) {
                values.extend(live.into_iter().map(|mut value| {
                    if matches!(value["state"].as_str(), Some("accepted" | "running"))
                        && let (Some(session), Some(id)) =
                            (value["session_id"].as_str(), value["request_id"].as_str())
                        && let Some(snapshot) = lane.live.snapshot(device, project, session, id)
                    {
                        value["stream_text"] = json!(snapshot.text);
                        if snapshot.truncated {
                            value["stream_truncated"] = json!(true);
                        }
                    }
                    value
                }));
            }
        }
        if let Value::Array(durable) = worker_progress::listing(pool, device, project) {
            values.extend(durable);
        }
        let mut seen = std::collections::BTreeSet::new();
        values.retain(|value| {
            seen.insert(value["request_id"].as_str().unwrap_or_default().to_owned())
        });
        // A terminal entry in an earlier lane must not hide another lane's live task.
        values.sort_by_key(|value| value["runtime_active"] != true);
        values.truncate(16);
        json!(values)
    }
}
