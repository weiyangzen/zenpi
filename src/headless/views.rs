//! Provider-independent headless & TUI slash views: resources, sessions, recovery, replay, and compaction.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde_json::json;

use super::dispatch_slash::{SlashDispatchError, bound_slash_text, execute_mailbox};
use super::{
    MAX_DOMAIN_VIEW_BYTES, MAX_SESSION_GC_RECEIPT_BYTES, MAX_SLASH_RESUME_BYTES,
    MAX_SLASH_RESUME_EVENT_BYTES, MAX_SLASH_RESUME_RECORDS, MAX_WORKSPACE_PATH_BYTES,
};
use crate::{
    core::Agent,
    session::{SessionStore, SessionSummary, unix_time_ms},
};

/// Collect one bounded resource snapshot for a host command.  This helper is
/// intentionally provider-independent: a malformed or expensive workspace
/// walk must never acquire the agent lock or submit a model turn.
pub fn collect_resource_snapshot(
    path: Option<&str>,
) -> Result<crate::resources::ResourceSnapshot, crate::resources::ResourceError> {
    let cwd = std::env::current_dir().map_err(crate::resources::ResourceError::Io)?;
    collect_resource_snapshot_at(path, &cwd)
}
pub fn collect_resource_snapshot_at(
    path: Option<&str>,
    workspace: &Path,
) -> Result<crate::resources::ResourceSnapshot, crate::resources::ResourceError> {
    let root = match path {
        Some(path) => resolve_workspace_path_at(path, workspace)
            .map_err(|_| crate::resources::ResourceError::PathDenied(PathBuf::from(path)))?,
        None => workspace
            .canonicalize()
            .map_err(crate::resources::ResourceError::Io)?,
    };
    crate::resources::ResourceCollector::new(root)?.collect()
}

/// Score every `--mode headless` process (including the current one) against a
/// per-process CPU/RSS budget. This is the headless-facing entry point for the
/// resource gate: a denied verdict means at least one worker exceeded a ceiling
/// or the host could not measure it.
pub fn footprint_gate(
    budget: crate::resources::HeadlessFootprintBudget,
) -> Result<crate::resources::HeadlessFootprintSummary, crate::resources::ResourceError> {
    budget.validate()?;
    Ok(crate::resources::headless_gate(budget))
}

/// Measure the running process once against a fresh CPU/RSS baseline. Hosts
/// that collect repeatedly should prefer [`collect_resource_snapshot`], which
/// reuses the process-wide baseline so CPU is averaged over the process
/// lifetime rather than reset to zero on every sample.
pub fn own_footprint(
    phase: crate::resources::FootprintPhase,
) -> crate::resources::HeadlessProcessFootprint {
    crate::resources::HeadlessFootprintSampler::new().sample(phase)
}

pub(super) fn owner_workspace(agent: Option<&Agent>) -> Result<PathBuf, SlashDispatchError> {
    let agent = agent.ok_or_else(|| SlashDispatchError {
        code: "agent_busy",
        message: "workspace inspection requires its project owner".into(),
    })?;
    Ok(agent
        .attachment_workspace_root()
        .unwrap_or_else(|| Path::new(&agent.session().header().cwd))
        .to_path_buf())
}

/// Resolve an explicit host inspection path beneath the process workspace.
/// This is intentionally stricter than the public tool path resolver: absolute
/// paths, parent traversal, and symlink components are rejected before any
/// file is opened. The returned path is canonical so a later collector can
/// enforce the same boundary even if the caller supplied `.` components.
fn resolve_workspace_path_at(raw: &str, workspace: &Path) -> Result<PathBuf, String> {
    if raw.trim().is_empty()
        || raw.len() > MAX_WORKSPACE_PATH_BYTES
        || raw.chars().any(char::is_control)
    {
        return Err("workspace path is empty, too long, or contains control characters".into());
    }
    let relative = Path::new(raw);
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err("workspace path must be relative and stay inside the current workspace".into());
    }
    let workspace = workspace
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let candidate = workspace.join(relative);
    // Reject links in every existing component, including a final link. This
    // avoids silently accepting an alias that happens to point back inside the
    // workspace and makes the no-symlink policy deterministic.
    let mut cursor = workspace.clone();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        cursor.push(part);
        match fs::symlink_metadata(&cursor) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("workspace path contains a symbolic link".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    let canonical = candidate
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if !canonical.starts_with(&workspace) {
        return Err("workspace path escapes the current workspace".into());
    }
    Ok(canonical)
}

/// Convert a resource snapshot to a protocol-safe value. Workspace inventory
/// is intentionally reported relative to the host rather than leaking the
/// process' absolute checkout path into JSONL logs.
pub fn serialized_resource_snapshot(
    snapshot: crate::resources::ResourceSnapshot,
) -> Result<serde_json::Value, serde_json::Error> {
    let mut value = serde_json::to_value(snapshot)?;
    if let Some(workspace) = value
        .get_mut("workspace")
        .and_then(serde_json::Value::as_object_mut)
    {
        workspace.insert("root".into(), serde_json::Value::String(".".into()));
    }
    Ok(value)
}

/// Return the sessions owned by the configured zenpi home. This is a
/// read-only projection for slash-command hosts; it does not create the
/// sessions directory and redacts absolute filesystem paths before crossing
/// the JSONL boundary.
pub fn list_session_summaries() -> Result<Vec<SessionSummary>, String> {
    let paths = crate::config::ConfigPaths::discover().map_err(|error| error.to_string())?;
    crate::session::list_sessions_with_fallback(&paths.sessions, paths.root.join("session.jsonl"))
        .map_err(|error| error.to_string())
}

/// Serialize a bounded, secret-free session listing for TUI/headless hosts.
pub fn session_list_view() -> Result<serde_json::Value, String> {
    let sessions = list_session_summaries()?;
    let values = sessions
        .iter()
        .map(serialized_session_summary)
        .collect::<Vec<_>>();
    Ok(json!({
        "command": "session",
        "route": "local",
        "accepted": true,
        "action": "list",
        "count": values.len(),
        "sessions": values,
    }))
}

pub fn session_search_view(query: &str) -> Result<serde_json::Value, String> {
    let paths = crate::config::ConfigPaths::discover().map_err(|error| error.to_string())?;
    session_search_view_in(&paths.sessions, query)
}

/// Search the owner-selected session directory. Hosts with a custom session
/// path must not silently fall back to the process-global config directory.
pub fn session_search_view_in(
    directory: &std::path::Path,
    query: &str,
) -> Result<serde_json::Value, String> {
    let hits =
        crate::session::search_sessions(directory, query, 32).map_err(|error| error.to_string())?;
    Ok(json!({
        "command": "session",
        "route": "local",
        "accepted": true,
        "action": "search",
        "query": query,
        "count": hits.len(),
        "matches": hits.iter().map(|hit| json!({
            "session": serialized_session_summary(&hit.summary),
            "matches": hit.matches,
            "snippets": hit.snippets,
        })).collect::<Vec<_>>(),
    }))
}

/// Translate a lower-left Arch master-session console submission (ZS1-148)
/// into the bounded command route the headless owner already understands.
///
/// The arch console is a conversation owned by the master session: a
/// `!command` becomes a [`crate::protocol::Command::UserShell`] request that the
/// existing host approval/shell owner executes, while any other text becomes a
/// [`crate::protocol::Command::Steer`] that joins the active master turn. This
/// helper never executes anything and therefore shares the exact bounded,
/// typed classification used by the TUI.
pub fn master_session_command(
    text: &str,
    expected_turn_id: Option<String>,
) -> Result<crate::protocol::Command, String> {
    match crate::tool_runtime::classify_master_session_input(text)
        .map_err(|error| error.to_string())?
    {
        crate::tool_runtime::MasterSessionCommand::Bash(command) => Ok(
            crate::protocol::Command::UserShell(crate::protocol::UserShellRequest {
                input: format!("!{command}"),
            }),
        ),
        crate::tool_runtime::MasterSessionCommand::Steer(text) => {
            Ok(crate::protocol::Command::Steer {
                text,
                expected_turn_id,
            })
        }
    }
}

/// Open an existing session for an idle agent. Unlike `Agent::resume_session`
/// this host-facing helper validates the target first, so a typo cannot create
/// a new journal and a symbolic-link target cannot redirect the final open
/// outside the caller's intended path.
pub fn open_session_path(agent: &mut Agent, raw_path: &str) -> Result<serde_json::Value, String> {
    open_session_path_with_commit(agent, raw_path, |_| Ok(()))
}

pub(crate) fn open_session_path_with_commit(
    agent: &mut Agent,
    raw_path: &str,
    commit: impl FnOnce(&crate::session::SessionStore) -> Result<(), crate::core::AgentError>,
) -> Result<serde_json::Value, String> {
    let path = validate_existing_session_path(raw_path)?;
    agent
        .resume_session_with_commit(path, commit)
        .map_err(|error| error.to_string())?;
    let summary = agent.snapshot().session;
    Ok(json!({
        "command": "session",
        "route": "local",
        "accepted": true,
        "action": "open",
        "session": serialized_session_summary(&summary),
    }))
}

/// Execute a durable session maintenance action without borrowing or
/// changing the active agent.  Fork/export/import deliberately take an
/// explicit source and destination so a typo cannot be interpreted as an
/// implicit active-session operation.  Sources must be clean, ordinary zenpi
/// journals; destinations must not already exist and are never overwritten.
/// All validation happens before a destination is opened or created.
pub fn session_maintenance_view(
    action: &crate::slash::SessionAction,
) -> Result<serde_json::Value, String> {
    use crate::slash::SessionAction;

    let (operation, source_raw, destination_raw) = match action {
        SessionAction::Fork {
            source,
            destination,
        } => ("fork", source.as_str(), destination.as_str()),
        SessionAction::Export {
            source,
            destination,
        } => ("export", source.as_str(), destination.as_str()),
        SessionAction::Import {
            source,
            destination,
        } => ("import", source.as_str(), destination.as_str()),
        _ => {
            return Err("session maintenance requires fork, export, or import".into());
        }
    };
    let source_path = validate_existing_session_path(source_raw)?;
    let source = SessionStore::open_existing(&source_path).map_err(|error| {
        format!("session {operation} source is not a readable journal: {error}")
    })?;
    validate_clean_session_source(&source, operation)?;
    let destination = validate_session_destination_path(destination_raw)?;

    // Keep the source immutable and let each structured SessionStore API own
    // its atomic copy/validation behavior. No shell, external diff, or model
    // call is involved in these local control-plane operations.
    let summary = match operation {
        "fork" => source
            .fork_to(&destination)
            .map(|store| store.summary())
            .map_err(|error| format!("session fork failed: {error}"))?,
        "export" => {
            source
                .export_to(&destination)
                .map_err(|error| format!("session export failed: {error}"))?;
            SessionStore::open_existing(&destination)
                .map_err(|error| format!("session export verification failed: {error}"))?
                .summary()
        }
        "import" => crate::session::import_session(&source_path, &destination)
            .map(|store| store.summary())
            .map_err(|error| format!("session import failed: {error}"))?,
        _ => unreachable!("operation was constrained above"),
    };

    Ok(json!({
        "command": "session",
        "route": "local",
        "accepted": true,
        "action": operation,
        "durable": true,
        "source": redact_session_path(&source_path.display().to_string()),
        "destination": redact_session_path(&destination.display().to_string()),
        "session": serialized_session_summary(&summary),
    }))
}

/// Execute the complete typed session lifecycle owner behind the shared slash
/// dispatcher.  The session module owns locking, identity and confirmation
/// checks; this adapter only resolves bounded host paths and projects a
/// secret-free receipt for TUI/headless callers.
pub fn session_lifecycle_view(
    action: &crate::slash::SessionAction,
    active_session: Option<&Path>,
) -> Result<serde_json::Value, String> {
    use crate::session::{
        SessionLifecycleReceipt as Receipt, SessionLifecycleRequest as Request,
        execute_session_lifecycle,
    };
    use crate::slash::SessionAction;

    if active_session.is_none()
        && !matches!(
            action,
            SessionAction::List
                | SessionAction::Search { .. }
                | SessionAction::Agents
                | SessionAction::Inspect { .. }
        )
    {
        return Err("session lifecycle mutation requires the active session owner".into());
    }
    let paths = crate::config::ConfigPaths::discover().map_err(|error| error.to_string())?;
    let request = match action {
        SessionAction::List => Request::List {
            directory: paths.sessions,
            include_archived: false,
        },
        SessionAction::Search { query } => return session_search_view(query),
        SessionAction::Agents => Request::Agents {
            directory: paths.sessions,
        },
        SessionAction::Inspect { path } => Request::Inspect {
            path: validate_existing_session_path(path)?,
        },
        SessionAction::ResumeLast => Request::ResumeLast {
            directory: paths.sessions,
        },
        SessionAction::Fork {
            source,
            destination,
        } => Request::Fork {
            source: validate_existing_session_path(source)?,
            destination: validate_session_destination_path(destination)?,
        },
        SessionAction::Export {
            source,
            destination,
        } => Request::Export {
            source: validate_existing_session_path(source)?,
            destination: validate_session_destination_path(destination)?,
        },
        SessionAction::Import {
            source,
            destination,
        } => Request::Import {
            source: validate_existing_session_path(source)?,
            destination: validate_session_destination_path(destination)?,
        },
        SessionAction::Migrate {
            source,
            destination,
        } => Request::Migrate {
            source: validate_existing_session_path(source)?,
            destination: validate_session_destination_path(destination)?,
        },
        SessionAction::Archive { path } => Request::Archive {
            path: validate_existing_session_path(path)?,
        },
        SessionAction::Unarchive { path } => Request::Unarchive {
            path: validate_existing_session_path(path)?,
        },
        SessionAction::Delete { path, confirmed } => Request::Delete {
            path: validate_existing_session_path(path)?,
            confirmed: *confirmed,
        },
        SessionAction::RetireMailbox { path, confirmed } => Request::RetireMailbox {
            path: validate_existing_session_path(path)?,
            confirmed: *confirmed,
        },
        SessionAction::Queue {
            source,
            recipient,
            request_id,
            payload,
            ttl_ms,
        } => Request::Queue {
            source: {
                let source_path = validate_existing_session_path(source)?;
                if active_session.is_none()
                    || !active_session.is_some_and(|active| same_path(active, &source_path))
                {
                    return Err("session queue source must be the active session owner".into());
                }
                source_path
            },
            recipient: validate_existing_session_path(recipient)?,
            request_id: request_id.clone(),
            payload: payload.clone(),
            ttl_ms: *ttl_ms,
        },
        SessionAction::Gc { policy } => Request::Gc {
            directory: paths.sessions,
            retain_newest: policy.retain_newest,
            older_than_ms: policy.older_than_seconds.saturating_mul(1_000),
            confirmed: policy.confirm,
        },
        SessionAction::New | SessionAction::Open { .. } => {
            return Err("session switch must use the active project session owner".into());
        }
    };
    let receipt = execute_session_lifecycle(request, active_session, unix_time_ms())
        .map_err(|error| error.to_string())?;
    let data = match receipt {
        Receipt::Catalog { sessions } => {
            let entries = sessions
                .iter()
                .map(|entry| {
                    let mut value = serialized_catalog_entry(entry);
                    if matches!(action, SessionAction::Agents) {
                        // A journal catalog is not live-owner evidence. Keep
                        // this explicit until a cross-process owner registry
                        // supplies a verified liveness projection.
                        value["owner_status"] = json!("unknown");
                        value["live_owner_verified"] = json!(false);
                    }
                    value
                })
                .collect::<Vec<_>>();
            json!({ "sessions": entries })
        }
        Receipt::Inspection { inspection } => json!({
            "session": serialized_session_summary(&inspection.summary),
            "turn_count": inspection.turns.len(),
            "event_count": inspection.events.len(),
            "recovery_warnings": inspection.recovery_warnings.len(),
        }),
        Receipt::Session { session } => json!({
            "session": serialized_catalog_entry(&session)
        }),
        Receipt::Deleted { path } => json!({
            "path": redact_session_path(&path.display().to_string())
        }),
        Receipt::Queued { message } => json!({
            "message_id": message.digest,
            "message": message,
            "execution_started": false,
        }),
        Receipt::GarbageCollected {
            removed,
            inspected,
            skipped_unowned,
        } => json!({
            "removed": removed.iter().map(|path| redact_session_path(&path.display().to_string())).collect::<Vec<_>>(),
            "inspected": inspected,
            "skipped_unowned": skipped_unowned,
        }),
    };
    let mut response = json!({
        "command": "session",
        "route": "local",
        "accepted": true,
        "action": session_action_name(action),
        "durable": true,
        "receipt": data,
    });
    // Keep the compatibility shape for callers that expect a top-level
    // catalog/session field while retaining the typed receipt projection.
    if let Some(object) = response.as_object_mut()
        && let Some(receipt_object) = data.as_object()
    {
        for key in ["sessions", "session", "message_id", "message", "removed"] {
            if let Some(value) = receipt_object.get(key) {
                object.insert(key.into(), value.clone());
            }
        }
    }
    let response = crate::security::redact_json(&response, &[]);
    if serde_json::to_vec(&response)
        .map_err(|error| error.to_string())?
        .len()
        > MAX_DOMAIN_VIEW_BYTES
    {
        return Err("session lifecycle receipt exceeds the bounded response limit".into());
    }
    Ok(response)
}

fn serialized_catalog_entry(entry: &crate::session::SessionCatalogEntry) -> serde_json::Value {
    let mut value = serialized_session_summary(&entry.summary);
    if let Some(object) = value.as_object_mut() {
        object.insert("archived".into(), json!(entry.archived));
        object.insert("last_activity_ms".into(), json!(entry.last_activity_ms));
    }
    value
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.canonicalize().ok() == right.canonicalize().ok()
}

fn session_action_name(action: &crate::slash::SessionAction) -> &'static str {
    use crate::slash::SessionAction;
    match action {
        SessionAction::New => "new",
        SessionAction::List => "list",
        SessionAction::Search { .. } => "search",
        SessionAction::Agents => "agents",
        SessionAction::Inspect { .. } => "inspect",
        SessionAction::Open { .. } => "open",
        SessionAction::ResumeLast => "resume_last",
        SessionAction::Fork { .. } => "fork",
        SessionAction::Export { .. } => "export",
        SessionAction::Import { .. } => "import",
        SessionAction::Migrate { .. } => "migrate",
        SessionAction::Archive { .. } => "archive",
        SessionAction::Unarchive { .. } => "unarchive",
        SessionAction::Delete { .. } => "delete",
        SessionAction::RetireMailbox { .. } => "retire-mailbox",
        SessionAction::Queue { .. } => "queue",
        SessionAction::Gc { .. } => "gc",
    }
}

/// `/session resume-last` must replace the active agent, not merely open and
/// drop a temporary store. This helper is intentionally separate from the
/// immutable lifecycle receipt adapter above.
pub fn resume_last_session_view(agent: &mut Agent) -> Result<serde_json::Value, String> {
    resume_last_session_view_with_commit(agent, |_| Ok(()))
}

pub(crate) fn resume_last_session_view_with_commit(
    agent: &mut Agent,
    commit: impl FnOnce(&crate::session::SessionStore) -> Result<(), crate::core::AgentError>,
) -> Result<serde_json::Value, String> {
    if agent.phase() != crate::core::AgentPhase::Idle {
        return Err("session resume-last is available only while the agent is idle".into());
    }
    let paths = crate::config::ConfigPaths::discover().map_err(|error| error.to_string())?;
    let store =
        crate::session::resume_last_session(&paths.sessions).map_err(|error| error.to_string())?;
    let path = store.path().to_owned();
    agent
        .resume_session_with_commit(path, commit)
        .map_err(|error| error.to_string())?;
    Ok(json!({
        "command": "session",
        "route": "local",
        "accepted": true,
        "action": "resume_last",
        "durable": true,
        "session": serialized_session_summary(&agent.snapshot().session),
    }))
}

/// Inspect or resolve recovery through the same owner in both transports.
pub fn recovery_view(
    agent: &mut Agent,
    action: &crate::slash::RecoveryAction,
) -> Result<serde_json::Value, String> {
    use crate::core::ToolRecoveryDecision;
    use crate::slash::RecoveryAction;

    if agent.phase() != crate::core::AgentPhase::Idle {
        return Err("recovery requires an idle session owner".into());
    }
    let resolution = match action {
        RecoveryAction::Inspect => None,
        RecoveryAction::Retry { operation_id } => Some((operation_id, ToolRecoveryDecision::Retry)),
        RecoveryAction::Abandon { operation_id } => {
            Some((operation_id, ToolRecoveryDecision::Abandon))
        }
        RecoveryAction::AbandonAll => None,
    };
    let mut batch_resolved: Vec<String> = Vec::new();
    let mut batch_failed: Vec<serde_json::Value> = Vec::new();
    if matches!(action, RecoveryAction::AbandonAll) {
        // A tool marker and a generic marker can refer to the same operation;
        // decide each operation once, tool first, and never stop the batch on
        // a single failure.
        let mut ids: Vec<String> = Vec::new();
        for id in agent
            .unknown_tool_outcomes()
            .iter()
            .map(|pending| pending.operation_id.clone())
            .chain(
                agent
                    .operation_recovery()
                    .iter()
                    .map(|pending| pending.operation_id.clone()),
            )
        {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        for id in ids {
            let result = (|| {
                if let Some(previous) = agent.session().events().iter().rev().find(|event| {
                    event["type"] == "tool_recovery_decided" && event["operation_id"] == id
                }) && previous["decision"] != json!(ToolRecoveryDecision::Abandon)
                {
                    return Err("recovery decision conflicts with durable decision".to_owned());
                }
                if agent
                    .unknown_tool_outcomes()
                    .iter()
                    .any(|pending| pending.operation_id == id)
                {
                    agent
                        .resolve_tool_outcome(&id, ToolRecoveryDecision::Abandon)
                        .map_err(|error| error.to_string())?;
                }
                if agent
                    .operation_recovery()
                    .iter()
                    .any(|pending| pending.operation_id == id)
                {
                    agent
                        .resolve_operation_recovery(&id, ToolRecoveryDecision::Abandon)
                        .map_err(|error| error.to_string())?;
                }
                Ok::<(), String>(())
            })();
            match result {
                Ok(()) => batch_resolved.push(id),
                Err(error) => batch_failed.push(json!({"operation_id": id, "error": error})),
            }
        }
    }
    if let Some((id, decision)) = resolution {
        if let Some(previous) =
            agent.session().events().iter().rev().find(|event| {
                event["type"] == "tool_recovery_decided" && event["operation_id"] == *id
            })
            && previous["decision"] != json!(decision)
        {
            return Err("recovery decision conflicts with durable decision".into());
        }
        if agent
            .unknown_tool_outcomes()
            .iter()
            .any(|pending| pending.operation_id == *id)
        {
            agent
                .resolve_tool_outcome(id, decision)
                .map_err(|error| error.to_string())?;
        }
        // Resolve generic markers too: they deliberately cannot be cleared by
        // merely acknowledging the startup warning or completing a tool reply.
        if agent
            .operation_recovery()
            .iter()
            .any(|pending| pending.operation_id == *id)
            || !agent.session().events().iter().any(|event| {
                event["type"] == "tool_recovery_decided" && event["operation_id"] == *id
            })
        {
            agent
                .resolve_operation_recovery(id, decision)
                .map_err(|error| error.to_string())?;
        }
    }
    let operations = agent.operation_recovery();
    let tools = agent.unknown_tool_outcomes();
    let pending_count = operations.len().saturating_add(tools.len());
    let value = json!({
        "command": "recovery", "route": "local", "accepted": true,
        "action": action, "execution_started": false, "automatic_retry": false,
        "pending_count": pending_count,
        "operations": operations.iter().take(64).collect::<Vec<_>>(),
        "tools": tools.iter().take(64).collect::<Vec<_>>(),
        "truncated": operations.len() > 64 || tools.len() > 64,
        "new_attempt_required": matches!(action, RecoveryAction::Retry { .. }),
        "resolved": batch_resolved,
        "failed": batch_failed,
    });
    Ok(crate::security::redact_json(&value, &[]))
}

/// Map the protocol mailbox request onto the shared session mailbox owner.
pub fn mailbox_slash_view(
    agent: &mut Agent,
    action: &crate::slash::MailboxAction,
) -> Result<serde_json::Value, String> {
    let request = match action {
        crate::slash::MailboxAction::Send {
            recipient_session_id,
            message_id,
            text,
            ttl_ms,
        } => crate::protocol::MailboxRequest::Send {
            recipient_session_id: recipient_session_id.clone(),
            message_id: message_id.clone(),
            text: text.clone(),
            ttl_ms: *ttl_ms,
        },
        crate::slash::MailboxAction::List {
            after_sequence,
            limit,
        } => crate::protocol::MailboxRequest::Receive {
            after_sequence: *after_sequence,
            limit: *limit,
        },
        crate::slash::MailboxAction::Acknowledge { message_id } => {
            crate::protocol::MailboxRequest::Acknowledge {
                message_id: message_id.clone(),
            }
        }
        crate::slash::MailboxAction::Claim { message_id } => {
            crate::protocol::MailboxRequest::Claim {
                message_id: message_id.clone(),
            }
        }
        crate::slash::MailboxAction::Complete {
            message_id,
            outcome,
            result,
        } => crate::protocol::MailboxRequest::Complete {
            message_id: message_id.clone(),
            outcome: *outcome,
            result: result.clone(),
        },
    };
    execute_mailbox(agent, &request)
        .map(|mut value| {
            if let Some(object) = value.as_object_mut() {
                object.insert("command".into(), json!("mailbox"));
                object.insert("route".into(), json!("local"));
                object.insert("accepted".into(), json!(true));
            }
            value
        })
        .map_err(|error| error.to_string())
}

/// Execute the explicitly confirmed session-retention owner for both TUI and
/// headless hosts. The active journal is excluded by identity, and the
/// session module performs the final ownership/symlink checks before removal.
pub fn session_gc_view(
    agent: &Agent,
    policy: &crate::slash::SessionGcPolicy,
) -> Result<serde_json::Value, String> {
    let paths = crate::config::ConfigPaths::discover().map_err(|error| error.to_string())?;
    session_gc_view_at(agent, policy, &paths.sessions)
}

/// Testable/embedded variant of [`session_gc_view`] with an explicit session
/// directory. Production hosts use the configured path above; embedders can
/// keep their own isolated home without mutating process-global environment.
pub fn session_gc_view_at(
    agent: &Agent,
    policy: &crate::slash::SessionGcPolicy,
    directory: &Path,
) -> Result<serde_json::Value, String> {
    if !policy.confirm {
        return Err("session gc requires explicit --yes confirmation".into());
    }
    if policy.retain_newest == 0 && policy.older_than_seconds == 0 {
        return Err("session gc requires a non-zero retention policy".into());
    }
    if policy.retain_newest > crate::slash::MAX_SESSION_GC_RETAIN_NEWEST
        || policy.older_than_seconds > crate::slash::MAX_SESSION_GC_AGE_SECONDS
    {
        return Err("session gc retention policy exceeds the bounded limit".into());
    }
    if agent.phase() != crate::core::AgentPhase::Idle {
        return Err("session gc is available only while the agent is idle".into());
    }
    let report = crate::session::garbage_collect_sessions_with_active(
        directory,
        crate::session::GarbageCollectionPolicy {
            retain_newest: policy.retain_newest,
            older_than_ms: policy.older_than_seconds.saturating_mul(1_000),
        },
        Some(agent.session().path()),
        unix_time_ms(),
    )
    .map_err(|error| error.to_string())?;
    let removed = report
        .removed
        .iter()
        .map(|path| bound_slash_text(&redact_session_path(&path.display().to_string()), 256))
        .collect::<Vec<_>>();
    let value = json!({
        "command": "session",
        "route": "local",
        "accepted": true,
        "action": "gc",
        "durable": true,
        "confirmed": true,
        "retention": {
            "retain_newest": policy.retain_newest,
            "older_than_seconds": policy.older_than_seconds,
        },
        "inspected": report.inspected,
        "skipped_unowned": report.skipped_unowned,
        "removed_count": report.removed.len(),
        "removed": removed,
    });
    let encoded = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
    if encoded.len() > MAX_SESSION_GC_RECEIPT_BYTES {
        return Err("session gc receipt exceeds the bounded response limit".into());
    }
    Ok(value)
}

fn validate_clean_session_source(source: &SessionStore, operation: &str) -> Result<(), String> {
    let valid_header = source
        .records()
        .first()
        .is_some_and(|record| record.kind == "session" && record.sequence == 0);
    if !valid_header || !source.recovery_warnings().is_empty() {
        return Err(format!(
            "session {operation} source must be a clean zenpi session journal"
        ));
    }
    Ok(())
}

fn validate_session_destination_path(raw_path: &str) -> Result<PathBuf, String> {
    if raw_path.trim().is_empty()
        || raw_path.len() > MAX_WORKSPACE_PATH_BYTES
        || raw_path.chars().any(char::is_control)
    {
        return Err(
            "session destination is empty, too long, or contains control characters".into(),
        );
    }
    let path = Path::new(raw_path);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("session destination must not contain parent traversal".into());
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err("session destination must not be a symbolic link".into())
        }
        Ok(_) => Err("session destination already exists".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_owned()),
        Err(error) => Err(error.to_string()),
    }
}

/// Replay a bounded suffix of the active durable journal for the local slash
/// owner.  Unlike the transport-level `resume` command (which replays an
/// in-memory event queue), this operation survives process restarts and writes
/// a `session_resumed` marker before reporting success.
pub fn resume_session_view(
    agent: &mut Agent,
    requested_sequence: Option<u64>,
) -> Result<serde_json::Value, String> {
    if agent.phase() == crate::core::AgentPhase::Closed {
        return Err("agent is closed".into());
    }
    if agent.phase() == crate::core::AgentPhase::Running {
        return Err("session replay is unavailable while the agent is busy".into());
    }
    let session = agent.session();
    let next_sequence = session.next_sequence();
    if requested_sequence.is_some_and(|sequence| sequence > next_sequence) {
        return Err(format!(
            "resume sequence is ahead of the session (next sequence is {next_sequence})"
        ));
    }
    let first_available = session.records().first().map(|record| record.sequence);
    let last_available = session.records().last().map(|record| record.sequence);
    let recovery_warnings = session
        .recovery_warnings()
        .iter()
        .take(32)
        .map(|warning| {
            json!({
                "line": warning.line,
                "reason": bound_slash_text(&warning.reason, 512),
            })
        })
        .collect::<Vec<_>>();
    let from_sequence = requested_sequence.unwrap_or_else(|| {
        last_available
            .or(first_available)
            .map(|last| last.saturating_sub(31))
            .unwrap_or(next_sequence)
    });
    let replay_gap = first_available.is_some_and(|first| from_sequence < first);
    let mut records = Vec::new();
    let mut retained_bytes = 0_usize;
    let mut truncated = false;
    for record in session
        .records()
        .iter()
        .filter(|record| record.sequence >= from_sequence)
    {
        if records.len() >= MAX_SLASH_RESUME_RECORDS {
            truncated = true;
            break;
        }
        let projected = project_session_record(record);
        let encoded_len = serde_json::to_vec(&projected)
            .map_err(|error| format!("resume projection failed: {error}"))?
            .len();
        if !records.is_empty()
            && retained_bytes.saturating_add(encoded_len) > MAX_SLASH_RESUME_BYTES
        {
            truncated = true;
            break;
        }
        retained_bytes = retained_bytes.saturating_add(encoded_len);
        records.push(projected);
    }
    if !truncated {
        truncated = session.records().iter().any(|record| {
            record.sequence >= from_sequence
                && record.sequence
                    > records
                        .last()
                        .and_then(|value| value.get("sequence"))
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(from_sequence)
        });
    }
    let replay_cursor = records
        .last()
        .and_then(|record| record.get("sequence"))
        .and_then(serde_json::Value::as_u64)
        .map_or(from_sequence, |sequence| sequence.saturating_add(1));
    let replayed = records.len();
    let recovered_operations = session
        .interrupted_operations()
        .into_iter()
        .map(|operation| {
            serde_json::json!({
                "operation_id": operation.operation_id,
                "kind": operation.kind,
                "turn_id": operation.turn_id,
                "retry_requires_confirmation": operation.retry_requires_confirmation,
            })
        })
        .collect::<Vec<_>>();
    // The marker is appended only after projection succeeds. A disk failure
    // therefore returns an error instead of claiming that recovery happened.
    let marker_sequence = agent.session().next_sequence();
    agent
        .session_mut()
        .append_event(json!({
            "type": "session_resumed",
            "operation": "resume",
            "trigger": "manual_slash",
            "requested_sequence": requested_sequence,
            "from_sequence": from_sequence,
            "replayed": replayed,
            "truncated": truncated,
            "replay_cursor": replay_cursor,
        }))
        .map_err(|error| format!("resume marker could not be persisted: {error}"))?;
    let next_sequence = agent.session().next_sequence();
    Ok(json!({
        "command": "resume",
        "route": "local",
        "accepted": true,
        // Keep the original slash response field while making the durable
        // journal interpretation explicit below.
        "sequence": requested_sequence,
        "durable": true,
        "requested_sequence": requested_sequence,
        "from_sequence": from_sequence,
        "first_available_sequence": first_available,
        "last_available_sequence": last_available,
        "replayed": replayed,
        "replay_gap": replay_gap,
        "truncated": truncated,
        "replay_cursor": replay_cursor,
        "next_sequence": next_sequence,
        "marker_sequence": marker_sequence,
        "recovery_warnings": recovery_warnings,
        "recovered_operations": recovered_operations,
        "records": records,
    }))
}

fn project_session_record(record: &crate::session::SessionRecord) -> serde_json::Value {
    match record.kind.as_str() {
        "session" => json!({
            "sequence": record.sequence,
            "kind": "session",
            "session_id": record.value().get("session_id"),
            "version": record.value().get("version"),
        }),
        "turn" => {
            let value = record.value();
            let turn = value.get("turn");
            let content = turn
                .and_then(|value| value.get("content"))
                .and_then(serde_json::Value::as_str)
                .map(|value| bound_slash_text(value, 4096));
            let original_len = turn
                .and_then(|value| value.get("content"))
                .and_then(serde_json::Value::as_str)
                .map_or(0, str::len);
            json!({
                "sequence": record.sequence,
                "kind": "turn",
                "id": turn.and_then(|value| value.get("id")),
                "parent_id": turn.and_then(|value| value.get("parent_id")),
                "role": turn.and_then(|value| value.get("role")),
                "content": content,
                "content_truncated": original_len > 4096,
            })
        }
        "event" => {
            let event = record.value().get("event").cloned().unwrap_or_default();
            let encoded_len = serde_json::to_vec(&event).map_or(0, |bytes| bytes.len());
            if encoded_len > MAX_SLASH_RESUME_EVENT_BYTES {
                json!({
                    "sequence": record.sequence,
                    "kind": "event",
                    "event_type": event.get("type").and_then(serde_json::Value::as_str),
                    "truncated": true,
                    "encoded_bytes": encoded_len,
                })
            } else {
                json!({
                    "sequence": record.sequence,
                    "kind": "event",
                    "event": event,
                })
            }
        }
        kind => json!({
            "sequence": record.sequence,
            "kind": kind,
            "redacted": true,
        }),
    }
}

/// Execute deterministic context compaction through the core owner and add a
/// small transport-neutral projection for TUI/headless callers.
pub fn compact_context_view(agent: &mut Agent) -> Result<serde_json::Value, String> {
    let report = agent
        .compact_context()
        .map_err(|error| format!("context compaction failed: {error}"))?;
    let mut value = serde_json::to_value(report)
        .map_err(|error| format!("context compaction response failed: {error}"))?;
    if let Some(object) = value.as_object_mut() {
        object.insert("command".into(), json!("compact"));
        object.insert("route".into(), json!("local"));
        object.insert("accepted".into(), json!(true));
        object.insert("durable".into(), json!(true));
        object.insert(
            "next_sequence".into(),
            json!(agent.session().next_sequence()),
        );
    }
    Ok(value)
}

fn serialized_session_summary(summary: &SessionSummary) -> serde_json::Value {
    json!({
        "path": redact_session_path(&summary.path),
        "session_id": summary.session_id,
        "created_at_ms": summary.created_at_ms,
        "turn_count": summary.turn_count,
        "handoff_count": summary.handoff_count,
        "handoff_record_count": summary.handoff_record_count,
        "runtime_intent_count": summary.runtime_intent_count,
        "event_count": summary.event_count,
        "recovery_warnings": summary.recovery_warnings,
        "next_seq": summary.next_seq,
    })
}

pub(super) fn serialized_agent_snapshot(
    agent: &Agent,
) -> Result<serde_json::Value, serde_json::Error> {
    let mut snapshot = agent.snapshot();
    snapshot.session.path = redact_session_path(&snapshot.session.path);
    let mut value = serde_json::to_value(snapshot)?;
    // Declared in the existing status response rather than in a new startup
    // handshake: a client that has not seen a capability must not send the
    // command it gates, and an older server rejects the unknown command.
    value["capabilities"] = json!(crate::protocol::CAPABILITIES);
    Ok(value)
}

fn redact_session_path(raw: &str) -> String {
    let path = Path::new(raw);
    if let (Ok(cwd), Ok(canonical)) = (
        std::env::current_dir().and_then(|path| path.canonicalize()),
        path.canonicalize(),
    ) && let Ok(relative) = canonical.strip_prefix(cwd)
    {
        let rendered = relative.display().to_string();
        return if rendered.is_empty() {
            ".".into()
        } else {
            format!("./{rendered}")
        };
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("<session:{name}>"))
        .unwrap_or_else(|| "<session>".into())
}

pub(super) fn validate_existing_session_path(raw_path: &str) -> Result<PathBuf, String> {
    if raw_path.trim().is_empty()
        || raw_path.len() > MAX_WORKSPACE_PATH_BYTES
        || raw_path.chars().any(char::is_control)
    {
        return Err("session path is empty, too long, or contains control characters".into());
    }
    let path = Path::new(raw_path);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("session path must not contain parent traversal".into());
    }
    // Check the final component lexically. Parent directories may be platform
    // aliases (for example macOS `/var` -> `/private/var`); the session store
    // itself uses `O_NOFOLLOW` for the final open and rejects a final symlink.
    // Rejecting every ancestor here would make ordinary temporary/session paths
    // unusable on those systems.
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("session path is not a regular file".into());
    }
    path.canonicalize().map_err(|error| error.to_string())
}

/// The checkpoint cursor names the transcript journal. Transport replay has
/// its own namespace and is reported separately by the headless owner.
pub fn inspect_checkpoint(agent: &Agent) -> crate::protocol::CheckpointInspection {
    crate::protocol::CheckpointInspection {
        cursor: crate::protocol::CheckpointCursor {
            session_id: agent.session().session_id().to_owned(),
            next_sequence: agent.session().next_sequence(),
        },
        cursor_scope: crate::protocol::CheckpointCursorScope::SessionJournal,
        reconnect_supported: false,
        acknowledgement_supported: false,
    }
}
