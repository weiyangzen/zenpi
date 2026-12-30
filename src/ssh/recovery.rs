//! Deterministic SSH disconnect and local-restart scene recovery engine.
//!
//! Given a validated [`SessionRecoverySnapshot`] (or [`SceneCheckpoint`]),
//! generates idempotent reattach plans that:
//! - Restore L1/L2 workspace identity, active CWD, and `BentoLayoutSpec` v1 mode.
//! - Reattach live remote durable PTY sessions with bounded `512 KiB` ring tail
//!   replay without spawning duplicate shells.
//! - Emit `{"type":"resume","from_sequence":N}` commands for every headless
//!   `zenpi` worker cursor while enforcing strict replay deduplication via
//!   [`SeenSequenceTracker`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::security::redact_text;
use crate::synergy::SessionRecoverySnapshot;
use crate::synergy::bento::{BentoError, BentoLayoutSpec, PageViewMode};
use crate::synergy::durable::{
    HeadlessEventSeq, MAX_RING_BYTES, SceneCheckpoint, is_retired_goal_cursor_key,
};
use crate::synergy::profile::{EffectiveProfile, EnvRefAllowlist, ProfileError};

use super::MAX_PATH_BYTES;

/// Hard upper bound on replayed PTY scrollback tail (`512 KiB`).
pub const MAX_RING_TAIL_BYTES: usize = MAX_RING_BYTES;
/// Maximum PTY sessions accepted in a single recovery plan.
pub const MAX_RECOVERY_PTYS: usize = 256;
/// Maximum headless agent streams accepted in a single recovery plan.
pub const MAX_RECOVERY_AGENTS: usize = 256;
/// Maximum active CWD byte length accepted in a recovery snapshot.
pub const MAX_CWD_BYTES: usize = MAX_PATH_BYTES;

/// Errors returned when validating recovery inputs or generating plans.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum RecoveryError {
    #[error("invalid recovery snapshot: {0}")]
    InvalidSnapshot(String),
    #[error(transparent)]
    InvalidLayout(#[from] BentoError),
    #[error("invalid identifier for `{field}`: {reason}")]
    InvalidIdentifier { field: &'static str, reason: String },
    #[error("invalid cwd: {0}")]
    InvalidCwd(String),
    #[error("recovery snapshot exceeds limit: {0}")]
    LimitExceeded(String),
    #[error("JSON serialization error: {0}")]
    Json(String),
    #[error("profile policy violation on reconnect: {0}")]
    ProfileViolation(String),
    #[error("secret or forbidden env entry refused in recovery snapshot: {0}")]
    SecretLeakRefused(String),
}

impl From<ProfileError> for RecoveryError {
    fn from(err: ProfileError) -> Self {
        match err {
            ProfileError::EnvRefContainsValue(_) | ProfileError::ForbiddenEnvRef(_) => {
                Self::SecretLeakRefused(err.to_string())
            }
            other => Self::ProfileViolation(other.to_string()),
        }
    }
}

/// Reconcile a pre-disconnect [`EffectiveProfile`] with an optional candidate
/// observed across SSH disconnect/reconnect, failing closed on any unauthorized
/// privilege escalation (`ApprovalLevel::rank` widening without `explicit_confirm`).
///
/// Always preserves `OC-002` deny-stickiness (`denied_tools` unioned) and
/// non-widening `allowed_tools` / `env_refs` unless `explicit_confirm == true`.
pub fn reconcile_recovered_profile(
    previous: &EffectiveProfile,
    candidate: Option<&EffectiveProfile>,
    explicit_confirm: bool,
) -> Result<EffectiveProfile, RecoveryError> {
    previous.validate()?;
    assert_profile_secret_free(previous)?;
    let Some(cand) = candidate else {
        return Ok(previous.clone());
    };
    reconcile_profile_inner(previous, cand, explicit_confirm, false)
}

/// Strict clamping variant of [`reconcile_recovered_profile`]: clamps
/// `approval_mode` to `min_restrictive(previous, candidate)` when widening is
/// attempted without `explicit_confirm` (`approval_clamped = true`).
pub fn clamp_recovered_profile(
    previous: &EffectiveProfile,
    candidate: &EffectiveProfile,
    explicit_confirm: bool,
) -> Result<EffectiveProfile, RecoveryError> {
    previous.validate()?;
    assert_profile_secret_free(previous)?;
    reconcile_profile_inner(previous, candidate, explicit_confirm, true)
}

fn reconcile_profile_inner(
    previous: &EffectiveProfile,
    cand: &EffectiveProfile,
    explicit_confirm: bool,
    clamp: bool,
) -> Result<EffectiveProfile, RecoveryError> {
    cand.validate()?;
    assert_profile_secret_free(cand)?;
    let widening = cand.approval_mode.rank() > previous.approval_mode.rank();
    if !explicit_confirm && widening && !clamp {
        return Err(RecoveryError::ProfileViolation(format!(
            "refusing silent approval escalation across SSH reconnect: {:?} -> {:?} (requires explicit_confirm)",
            previous.approval_mode, cand.approval_mode
        )));
    }
    let approval_mode = if explicit_confirm {
        cand.approval_mode
    } else {
        previous.approval_mode.min_restrictive(cand.approval_mode)
    };
    let tools_policy = previous
        .tools_policy
        .cascade(Some(&cand.tools_policy), explicit_confirm);
    let env_refs = if explicit_confirm {
        cand.env_refs.clone()
    } else {
        EnvRefAllowlist::from_keys(
            previous
                .env_refs
                .keys()
                .intersection(cand.env_refs.keys())
                .cloned(),
        )?
    };
    let resolved = EffectiveProfile {
        schema_version: cand.schema_version,
        provider_profile: cand
            .provider_profile
            .clone()
            .or_else(|| previous.provider_profile.clone()),
        model: cand.model.clone().or_else(|| previous.model.clone()),
        reasoning_effort: cand
            .reasoning_effort
            .clone()
            .or_else(|| previous.reasoning_effort.clone()),
        approval_mode,
        approval_clamped: !explicit_confirm && widening && clamp,
        explicit_confirm_used: explicit_confirm && widening,
        tools_policy,
        accent: cand.accent,
        env_refs,
        memory_tier: cand.memory_tier,
        layout_template: cand.layout_template,
        pin_prefix: cand.pin_prefix,
    };
    resolved.validate()?;
    Ok(resolved)
}

/// Fail-closed audit asserting ZERO plaintext secrets, literal `KEY=VAL`, or
/// forbidden loader/shell/SSH hijack keys (`LD_*`, `DYLD_*`, `PATH`, `HOME`,
/// `SSH_*`, `GIT_SSH*`) are present in `snapshot`'s profile or metadata.
pub fn validate_recovery_snapshot_secret_free(
    snapshot: &SessionRecoverySnapshot,
) -> Result<(), RecoveryError> {
    if let Some(profile) = &snapshot.effective_profile {
        profile.validate()?;
        assert_profile_secret_free(profile)?;
    }
    for (field, value) in [
        ("workspace_id", snapshot.workspace_id.as_str()),
        ("page_id", snapshot.page_id.as_str()),
        ("cwd", snapshot.cwd.as_str()),
    ] {
        assert_text_secret_free(field, value)?;
    }
    if let Some(host_id) = snapshot.host_id.as_deref() {
        assert_text_secret_free("host_id", host_id)?;
    }
    Ok(())
}

/// Serialize a [`SessionRecoverySnapshot`] to JSON only after proving it is valid
/// and contains zero plaintext secrets or forbidden `env_refs`.
pub fn serialize_recovery_snapshot_safe(
    snapshot: &SessionRecoverySnapshot,
) -> Result<String, RecoveryError> {
    snapshot.validate()?;
    validate_recovery_snapshot_secret_free(snapshot)?;
    let json = serde_json::to_string(snapshot).map_err(|e| RecoveryError::Json(e.to_string()))?;
    assert_text_secret_free("recovery_snapshot_json", &json)?;
    Ok(json)
}

fn assert_profile_secret_free(profile: &EffectiveProfile) -> Result<(), RecoveryError> {
    profile.env_refs.validate()?;
    for key in profile.env_refs.keys() {
        assert_text_secret_free("env_refs", key)?;
    }
    for (field, opt) in [
        ("provider_profile", profile.provider_profile.as_deref()),
        ("model", profile.model.as_deref()),
        ("reasoning_effort", profile.reasoning_effort.as_deref()),
    ] {
        if let Some(val) = opt {
            assert_text_secret_free(field, val)?;
        }
    }
    Ok(())
}

fn assert_text_secret_free(field: &str, text: &str) -> Result<(), RecoveryError> {
    if redact_text(text, &[]) != text {
        return Err(RecoveryError::SecretLeakRefused(format!(
            "`{field}` contains redactable secret material"
        )));
    }
    let lower = text.to_ascii_lowercase();
    for marker in [
        "-----begin ",
        "bearer ",
        "sk-proj-",
        "sk-ant-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "aiza",
        "akia",
        "api_key=",
        "secret_key=",
        "access_token=",
        "password=",
    ] {
        if lower.contains(marker) {
            return Err(RecoveryError::SecretLeakRefused(format!(
                "`{field}` contains forbidden plaintext secret marker `{marker}`"
            )));
        }
    }
    Ok(())
}

/// Strict contiguous advancement decision returned by [`SeenSequenceTracker::accept_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceDecision {
    /// Matches exact next expected sequence (`last_applied + 1` or initial start); watermark advanced.
    Apply,
    /// Already applied (`seq <= last_applied`); ignore safely without modifying watermark.
    Duplicate,
    /// Non-contiguous jump (`seq > expected`); watermark NOT advanced.
    Gap { expected: u64, observed: u64 },
}

impl SequenceDecision {
    pub const fn should_apply(self) -> bool {
        matches!(self, Self::Apply)
    }
}

/// Strict contiguous per-agent sequence guard (`Duplicate` / `Apply` / `Gap`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeenSequenceTracker {
    last_applied: BTreeMap<String, u64>,
    expected_start: BTreeMap<String, u64>,
}

impl SeenSequenceTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_expected_start(&mut self, agent_id: impl Into<String>, start_seq: u64) {
        self.expected_start.insert(agent_id.into(), start_seq);
    }

    pub fn seed_watermark(&mut self, agent_id: impl Into<String>, last_applied_seq: u64) {
        self.last_applied
            .entry(agent_id.into())
            .and_modify(|current| *current = (*current).max(last_applied_seq))
            .or_insert(last_applied_seq);
    }

    pub fn apply_authoritative_snapshot(&mut self, agent_id: impl Into<String>, snapshot_seq: u64) {
        self.seed_watermark(agent_id, snapshot_seq);
    }

    pub fn last_applied(&self, agent_id: &str) -> Option<u64> {
        self.last_applied.get(agent_id).copied()
    }

    pub fn checked_next_from_sequence(&self, agent_id: &str) -> Option<u64> {
        match self.last_applied.get(agent_id) {
            Some(&last) => last.checked_add(1),
            None => Some(self.expected_start.get(agent_id).copied().unwrap_or(0)),
        }
    }

    pub fn next_from_sequence(&self, agent_id: &str) -> u64 {
        self.checked_next_from_sequence(agent_id)
            .unwrap_or(u64::MAX)
    }

    /// Enforce strict contiguous sequence advancement without skipping gaps.
    pub fn accept_event(&mut self, agent_id: &str, seq: u64) -> SequenceDecision {
        let Some(expected) = self.checked_next_from_sequence(agent_id) else {
            return SequenceDecision::Duplicate;
        };
        match seq.cmp(&expected) {
            std::cmp::Ordering::Less => SequenceDecision::Duplicate,
            std::cmp::Ordering::Equal => {
                self.last_applied.insert(agent_id.to_owned(), seq);
                SequenceDecision::Apply
            }
            std::cmp::Ordering::Greater => SequenceDecision::Gap {
                expected,
                observed: seq,
            },
        }
    }

    pub fn watermarks(&self) -> &BTreeMap<String, u64> {
        &self.last_applied
    }
}

const fn default_resume_schema_version() -> u16 {
    crate::protocol::PROTOCOL_VERSION
}

/// Wire command matching `zenpi`'s headless JSONL v2 resume contract:
/// `{"schema_version":2,"type":"resume","from_sequence":N}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeadlessResumeCommand {
    #[serde(default = "default_resume_schema_version")]
    pub schema_version: u16,
    #[serde(rename = "type")]
    pub kind: String,
    pub from_sequence: u64,
}

impl HeadlessResumeCommand {
    pub fn new(from_sequence: u64) -> Self {
        Self {
            schema_version: default_resume_schema_version(),
            kind: "resume".to_owned(),
            from_sequence,
        }
    }

    pub fn to_json(&self) -> Result<String, RecoveryError> {
        serde_json::to_string(self).map_err(|err| RecoveryError::Json(err.to_string()))
    }
}

/// Planned workspace/page/layout restoration step.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceRestore {
    pub workspace_id: String,
    pub page_id: String,
    pub host_id: Option<String>,
    pub cwd: String,
    pub mode: PageViewMode,
    pub layout: BentoLayoutSpec,
    /// Preserved resolved L1/L2 effective profile across disconnect/reconnect.
    pub effective_profile: Option<EffectiveProfile>,
}

/// Planned PTY reattach (or respawn if dead) with bounded `512 KiB` ring tail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyReattachAction {
    pub pty_id: String,
    /// `false` when the remote durable PTY is alive (reattach, no duplicate shell).
    pub spawn_new_shell: bool,
    pub ring_tail: Vec<u8>,
    pub truncated: bool,
    pub dropped_bytes: usize,
}

/// Planned headless agent stream resumption command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentResumeAction {
    pub agent_id: String,
    pub last_applied_seq: u64,
    pub from_sequence: u64,
    pub command: HeadlessResumeCommand,
    pub command_json: String,
}

/// Complete deterministic recovery plan derived from a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveryPlan {
    pub workspace: WorkspaceRestore,
    pub pty_actions: Vec<PtyReattachAction>,
    pub agent_resumes: Vec<AgentResumeAction>,
    pub updated_ms: u64,
}

/// Transport-agnostic execution port applying a [`RecoveryPlan`].
pub trait RecoveryExecutor: Send {
    fn restore_workspace(&mut self, workspace: &WorkspaceRestore) -> Result<(), String>;
    fn reattach_pty(&mut self, pty_id: &str, replay_tail: &[u8]) -> Result<(), String>;
    fn spawn_pty(&mut self, pty_id: &str, cwd: &str, replay_tail: &[u8]) -> Result<(), String>;
    fn send_headless_resume(&mut self, agent_id: &str, command_json: &str) -> Result<(), String>;
}

/// Outcome report emitted by [`SceneRestorer::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryOutcome {
    pub workspace_restored: bool,
    pub reattached_ptys: Vec<String>,
    pub spawned_ptys: Vec<String>,
    pub resumed_agents: Vec<(String, u64)>,
    pub truncated_tails: Vec<String>,
    pub dedup_watermarks: BTreeMap<String, u64>,
    pub errors: Vec<String>,
}

impl RecoveryOutcome {
    pub fn is_clean(&self) -> bool {
        self.workspace_restored && self.errors.is_empty()
    }
}

/// Deterministic scene recovery planner/executor with replay deduplication
/// and fail-closed L1/L2 `EffectiveProfile` non-escalation across reconnects.
#[derive(Debug, Clone, Default)]
pub struct SceneRestorer {
    tracker: SeenSequenceTracker,
    pinned_profiles: BTreeMap<(String, String), EffectiveProfile>,
}

impl SceneRestorer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pin the authoritative pre-disconnect [`EffectiveProfile`] for
    /// `(workspace_id, page_id)` so subsequent reconnect plans fail closed on
    /// any unauthorized approval widening or dropped `denied_tools`.
    pub fn pin_effective_profile(
        &mut self,
        workspace_id: impl Into<String>,
        page_id: impl Into<String>,
        profile: EffectiveProfile,
    ) -> Result<(), RecoveryError> {
        profile.validate()?;
        assert_profile_secret_free(&profile)?;
        self.pinned_profiles
            .insert((workspace_id.into(), page_id.into()), profile);
        Ok(())
    }

    pub fn pinned_profile(&self, workspace_id: &str, page_id: &str) -> Option<&EffectiveProfile> {
        self.pinned_profiles
            .get(&(workspace_id.to_owned(), page_id.to_owned()))
    }

    pub fn filter_replayed_event(&mut self, agent_id: &str, seq: u64) -> SequenceDecision {
        self.tracker.accept_event(agent_id, seq)
    }

    pub fn resume_command_for_gap(
        expected: u64,
    ) -> Result<(HeadlessResumeCommand, String), RecoveryError> {
        let command = HeadlessResumeCommand::new(expected);
        let json = command.to_json()?;
        Ok((command, json))
    }

    /// Validate `snapshot` fail-closed and generate an idempotent [`RecoveryPlan`].
    /// Refuses silent `ApprovalLevel` escalation relative to any pinned pre-disconnect
    /// profile (`explicit_confirm = false`).
    pub fn plan(
        &self,
        snapshot: &SessionRecoverySnapshot,
        alive_ptys: &BTreeSet<String>,
    ) -> Result<RecoveryPlan, RecoveryError> {
        self.plan_with_confirm(snapshot, alive_ptys, false)
    }

    /// Validate `snapshot` fail-closed and generate an idempotent [`RecoveryPlan`],
    /// reconciling any pinned pre-disconnect profile with `explicit_confirm`.
    pub fn plan_with_confirm(
        &self,
        snapshot: &SessionRecoverySnapshot,
        alive_ptys: &BTreeSet<String>,
        explicit_confirm: bool,
    ) -> Result<RecoveryPlan, RecoveryError> {
        snapshot.validate()?;
        validate_recovery_snapshot_secret_free(snapshot)?;
        validate_identifier(&snapshot.workspace_id, "workspace_id")?;
        validate_identifier(&snapshot.page_id, "page_id")?;
        if let Some(host_id) = &snapshot.host_id {
            validate_identifier(host_id, "host_id")?;
        }
        validate_cwd(&snapshot.cwd)?;

        let effective_profile = match self.pinned_profile(&snapshot.workspace_id, &snapshot.page_id)
        {
            Some(pinned) => Some(reconcile_recovered_profile(
                pinned,
                snapshot.effective_profile.as_ref(),
                explicit_confirm,
            )?),
            None => snapshot.effective_profile.clone(),
        };

        let check_limit = |len: usize, max: usize, what: &str| {
            (len <= max).then_some(()).ok_or_else(|| {
                RecoveryError::LimitExceeded(format!("{what} count {len} exceeds maximum {max}"))
            })
        };
        check_limit(snapshot.pty_ids.len(), MAX_RECOVERY_PTYS, "pty")?;
        check_limit(
            snapshot.headless_sequences.len(),
            MAX_RECOVERY_AGENTS,
            "headless agent",
        )?;

        let mut seen_ptys = BTreeSet::new();
        let mut pty_actions = Vec::with_capacity(snapshot.pty_ids.len());
        for pty_id in &snapshot.pty_ids {
            validate_identifier(pty_id, "pty_id")?;
            if !seen_ptys.insert(pty_id.as_str()) {
                return Err(RecoveryError::InvalidSnapshot(format!(
                    "duplicate pty_id `{pty_id}`"
                )));
            }
            let (ring_tail, dropped_bytes) = snapshot.scrollback_tail.get(pty_id).map_or_else(
                || (Vec::new(), 0),
                |t| truncate_utf8_tail(t, MAX_RING_TAIL_BYTES),
            );
            pty_actions.push(PtyReattachAction {
                pty_id: pty_id.clone(),
                spawn_new_shell: !alive_ptys.contains(pty_id),
                ring_tail,
                truncated: dropped_bytes > 0,
                dropped_bytes,
            });
        }

        let mut agent_resumes = Vec::with_capacity(snapshot.headless_sequences.len());
        for (agent_id, &snapshot_last_seq) in &snapshot.headless_sequences {
            if is_retired_goal_cursor_key(agent_id) {
                continue;
            }
            validate_identifier(agent_id, "agent_id")?;
            let last_applied_seq = self
                .tracker
                .last_applied(agent_id)
                .map_or(snapshot_last_seq, |current| current.max(snapshot_last_seq));
            let from_sequence = HeadlessEventSeq::new(last_applied_seq)
                .next_from_sequence()
                .ok_or_else(|| {
                    RecoveryError::InvalidSnapshot(format!(
                        "sequence cursor overflow for agent `{agent_id}`"
                    ))
                })?;
            let command = HeadlessResumeCommand::new(from_sequence);
            let command_json = command.to_json()?;
            agent_resumes.push(AgentResumeAction {
                agent_id: agent_id.clone(),
                last_applied_seq,
                from_sequence,
                command,
                command_json,
            });
        }

        Ok(RecoveryPlan {
            workspace: WorkspaceRestore {
                workspace_id: snapshot.workspace_id.clone(),
                page_id: snapshot.page_id.clone(),
                host_id: snapshot.host_id.clone(),
                cwd: snapshot.cwd.clone(),
                mode: snapshot.layout.mode,
                layout: snapshot.layout.clone(),
                effective_profile,
            },
            pty_actions,
            agent_resumes,
            updated_ms: snapshot.updated_ms,
        })
    }

    /// Build a [`RecoveryPlan`] directly from a durable [`SceneCheckpoint`],
    /// projecting ONLY [`SceneCheckpoint::live_headless_cursors`] so retired
    /// `goal:<target>` keys never produce agent resume actions.
    pub fn plan_from_checkpoint(
        &self,
        checkpoint: &SceneCheckpoint,
        host_id: Option<String>,
        scrollback_tail: &BTreeMap<String, String>,
        alive_ptys: &BTreeSet<String>,
    ) -> Result<RecoveryPlan, RecoveryError> {
        checkpoint
            .validate()
            .map_err(|err| RecoveryError::InvalidSnapshot(err.to_string()))?;
        let mut snapshot = checkpoint.to_recovery_snapshot().ok_or_else(|| {
            RecoveryError::InvalidSnapshot("checkpoint missing active workspace or page".to_owned())
        })?;
        snapshot.host_id = host_id;
        snapshot.scrollback_tail = scrollback_tail.clone();
        snapshot.headless_sequences = checkpoint
            .live_headless_cursors()
            .into_iter()
            .map(|(agent_id, seq)| (agent_id, seq.as_u64()))
            .collect();
        self.plan(&snapshot, alive_ptys)
    }

    /// Apply `plan` through `executor` and monotonically seed dedup watermarks.
    pub fn execute(
        &mut self,
        plan: &RecoveryPlan,
        executor: &mut dyn RecoveryExecutor,
    ) -> RecoveryOutcome {
        let mut errors = Vec::new();
        let workspace_restored = match executor.restore_workspace(&plan.workspace) {
            Ok(()) => {
                if let Some(profile) = &plan.workspace.effective_profile {
                    self.pinned_profiles.insert(
                        (
                            plan.workspace.workspace_id.clone(),
                            plan.workspace.page_id.clone(),
                        ),
                        profile.clone(),
                    );
                }
                true
            }
            Err(err) => {
                errors.push(format!("workspace restore failed: {err}"));
                false
            }
        };

        let (mut reattached_ptys, mut spawned_ptys, mut truncated_tails) =
            (Vec::new(), Vec::new(), Vec::new());
        for pty in &plan.pty_actions {
            if pty.truncated {
                truncated_tails.push(pty.pty_id.clone());
            }
            let (res, dest, label) = if !pty.spawn_new_shell {
                (
                    executor.reattach_pty(&pty.pty_id, &pty.ring_tail),
                    &mut reattached_ptys,
                    "reattach",
                )
            } else {
                (
                    executor.spawn_pty(&pty.pty_id, &plan.workspace.cwd, &pty.ring_tail),
                    &mut spawned_ptys,
                    "spawn",
                )
            };
            match res {
                Ok(()) => dest.push(pty.pty_id.clone()),
                Err(err) => errors.push(format!("pty {label} `{}` failed: {err}", pty.pty_id)),
            }
        }

        let mut resumed_agents = Vec::new();
        for a in &plan.agent_resumes {
            self.tracker
                .seed_watermark(a.agent_id.clone(), a.last_applied_seq);
            match executor.send_headless_resume(&a.agent_id, &a.command_json) {
                Ok(()) => resumed_agents.push((a.agent_id.clone(), a.from_sequence)),
                Err(err) => errors.push(format!("agent resume `{}` failed: {err}", a.agent_id)),
            }
        }

        RecoveryOutcome {
            workspace_restored,
            reattached_ptys,
            spawned_ptys,
            resumed_agents,
            truncated_tails,
            dedup_watermarks: self.tracker.watermarks().clone(),
            errors,
        }
    }
}

/// Retain at most the newest `cap` bytes of `text` aligned on a UTF-8 boundary.
pub fn truncate_utf8_tail(text: &str, cap: usize) -> (Vec<u8>, usize) {
    let bytes = text.as_bytes();
    if bytes.len() <= cap {
        return (bytes.to_vec(), 0);
    }
    let mut start = bytes.len() - cap;
    while start < bytes.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    (bytes[start..].to_vec(), start)
}

fn validate_identifier(value: &str, field: &'static str) -> Result<(), RecoveryError> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(RecoveryError::InvalidIdentifier {
            field,
            reason: "must be non-empty and free of control characters".to_owned(),
        });
    }
    Ok(())
}

fn validate_cwd(cwd: &str) -> Result<(), RecoveryError> {
    if cwd.is_empty() || cwd.len() > MAX_CWD_BYTES || cwd.chars().any(char::is_control) {
        return Err(RecoveryError::InvalidCwd(
            "cwd must be non-empty, <= 4096 bytes, and free of control characters".to_owned(),
        ));
    }
    Ok(())
}
