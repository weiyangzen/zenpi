//! Project identities and directory selection, independent of BentoBox panes.
//!
//! A host prepares a candidate with `with_directory`, prepares its session,
//! tools and configuration for `candidate.active().cwd()`, then publishes both
//! together. The owner pool prepares sessions without changing the process cwd.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

mod checkpoint;
mod pool_core;
#[cfg(feature = "remote")]
mod pool_receipts;
mod pool_subtabs;
#[cfg(feature = "remote")]
mod remote_state;
mod worktree_git;

#[cfg(feature = "remote")]
pub(crate) use checkpoint::read_owner_checkpoint;
use checkpoint::{OwnerCheckpoint, core_checkpoint};
#[cfg(feature = "remote")]
use remote_state::{RemoteWorkspaceState, WorkspaceReceipt};
pub use worktree_git::{
    MAX_PROJECT_SUBTABS, WorktreeEntry, add_worktree, list_worktrees, remove_worktree,
    validate_worktree_removal,
};
pub const PROJECT_WORKSPACE_SCHEMA_VERSION: u16 = 1;
/// Resource caps for retained project identities and their JSON checkpoint.
pub const MAX_PROJECT_TABS: usize = 64;
pub const MAX_PROJECT_PATH_BYTES: usize = 4096;
pub const MAX_PROJECT_WORKSPACE_BYTES: usize = 512 * 1024;

/// Stable across restarts and independent of the displayed directory name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectId(String);

impl ProjectId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectTab {
    id: ProjectId,
    cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<crate::synergy::profile::ProjectTabProfile>,
}

impl ProjectTab {
    pub fn id(&self) -> &ProjectId {
        &self.id
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn profile(&self) -> Option<&crate::synergy::profile::ProjectTabProfile> {
        self.profile.as_ref()
    }

    /// Display text only; callers must use terminal cell widths for hit tests.
    /// Identically named directories deliberately have distinct IDs.
    pub fn title(&self) -> &str {
        self.cwd
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_else(|| self.cwd.to_str().expect("validated UTF-8 cwd"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenOutcome {
    Cancelled,
    Opened(ProjectId),
    Selected(ProjectId),
}

#[derive(Debug, Error)]
pub enum ProjectWorkspaceError {
    #[error("select an existing working folder")]
    EmptyPath,
    #[error("working folder must be an existing directory")]
    NotDirectory,
    #[error(
        "working folder must be UTF-8, at most {MAX_PROJECT_PATH_BYTES} bytes, and contain no control characters"
    )]
    InvalidPath,
    #[error("relative selection requires an absolute base directory")]
    RelativeBase,
    #[error("project tab limit reached ({MAX_PROJECT_TABS})")]
    Capacity,
    #[error("project tab was not found")]
    UnknownProject,
    #[error("the last project tab cannot be closed")]
    LastProject,
    #[error("unsupported project workspace schema")]
    Schema,
    #[error("project checkpoint identity or selection is invalid")]
    InvalidCheckpoint,
    #[error("project checkpoint exceeds {MAX_PROJECT_WORKSPACE_BYTES} bytes")]
    CheckpointTooLarge,
    #[error("working folder I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("project checkpoint JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// The checkpoint contains no credentials, transcript, or layout data.
/// Deserialize only via `from_json_bytes`, which validates all identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectWorkspace {
    schema_version: u16,
    tabs: Vec<ProjectTab>,
    active: Option<ProjectId>,
}

impl Default for ProjectWorkspace {
    fn default() -> Self {
        Self {
            schema_version: PROJECT_WORKSPACE_SCHEMA_VERSION,
            tabs: Vec::new(),
            active: None,
        }
    }
}

impl ProjectWorkspace {
    pub fn tabs(&self) -> &[ProjectTab] {
        &self.tabs
    }

    pub fn active(&self) -> Option<&ProjectTab> {
        self.active
            .as_ref()
            .and_then(|id| self.tabs.iter().find(|tab| &tab.id == id))
    }

    /// Prepare a new projection without changing the current selection. A
    /// picker passes `None` on cancellation; there is never a placeholder tab.
    /// Host context preparation may fail after this returns: discard the
    /// candidate in that case and retain the current workspace and owner.
    pub fn with_directory(
        &self,
        selected: Option<&Path>,
        base: &Path,
    ) -> Result<(Self, OpenOutcome), ProjectWorkspaceError> {
        let Some(selected) = selected else {
            return Ok((self.clone(), OpenOutcome::Cancelled));
        };
        let cwd = normalize_directory(selected, base)?;
        let id = directory_id(&cwd);
        let mut candidate = self.clone();
        let outcome = if candidate.tabs.iter().any(|tab| tab.id == id) {
            OpenOutcome::Selected(id.clone())
        } else {
            if candidate.tabs.len() >= MAX_PROJECT_TABS {
                return Err(ProjectWorkspaceError::Capacity);
            }
            candidate.tabs.push(ProjectTab {
                id: id.clone(),
                cwd,
                profile: None,
            });
            OpenOutcome::Opened(id.clone())
        };
        candidate.active = Some(id);
        Ok((candidate, outcome))
    }

    /// Selection candidates use IDs, never names or mutable display indices.
    pub fn with_active(&self, id: &ProjectId) -> Result<Self, ProjectWorkspaceError> {
        let tab = self
            .tabs
            .iter()
            .find(|tab| &tab.id == id)
            .ok_or(ProjectWorkspaceError::UnknownProject)?;
        // Recheck availability before the host starts preparing this owner.
        if normalize_directory(&tab.cwd, &tab.cwd)? != tab.cwd {
            return Err(ProjectWorkspaceError::InvalidCheckpoint);
        }
        let mut candidate = self.clone();
        candidate.active = Some(id.clone());
        Ok(candidate)
    }

    pub fn with_tab_profile(
        &self,
        id: &ProjectId,
        profile: Option<crate::synergy::profile::ProjectTabProfile>,
    ) -> Result<Self, ProjectWorkspaceError> {
        if let Some(p) = &profile {
            p.validate()
                .map_err(|_| ProjectWorkspaceError::InvalidCheckpoint)?;
        }
        let index = self
            .tabs
            .iter()
            .position(|tab| &tab.id == id)
            .ok_or(ProjectWorkspaceError::UnknownProject)?;
        let mut candidate = self.clone();
        candidate.tabs[index].profile = profile;
        Ok(candidate)
    }

    pub fn without_project(&self, id: &ProjectId) -> Result<Self, ProjectWorkspaceError> {
        let index = self
            .tabs
            .iter()
            .position(|tab| &tab.id == id)
            .ok_or(ProjectWorkspaceError::UnknownProject)?;
        if self.tabs.len() == 1 {
            return Err(ProjectWorkspaceError::LastProject);
        }
        let mut candidate = self.clone();
        candidate.tabs.remove(index);
        if candidate.active.as_ref() == Some(id) {
            let next = index.min(candidate.tabs.len() - 1);
            candidate.active = Some(candidate.tabs[next].id.clone());
        }
        Ok(candidate)
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, ProjectWorkspaceError> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_PROJECT_WORKSPACE_BYTES {
            return Err(ProjectWorkspaceError::CheckpointTooLarge);
        }
        Ok(bytes)
    }

    /// Restore all-or-nothing. Missing directories, aliases, duplicate IDs,
    /// invalid selection and unsupported schemas leave the caller unchanged.
    /// Restoring does not create directories, sessions, or configuration.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, ProjectWorkspaceError> {
        if bytes.len() > MAX_PROJECT_WORKSPACE_BYTES {
            return Err(ProjectWorkspaceError::CheckpointTooLarge);
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Checkpoint {
            schema_version: u16,
            tabs: Vec<ProjectTab>,
            active: Option<ProjectId>,
        }
        let saved: Checkpoint = serde_json::from_slice(bytes)?;
        if saved.schema_version != PROJECT_WORKSPACE_SCHEMA_VERSION {
            return Err(ProjectWorkspaceError::Schema);
        }
        if saved.tabs.len() > MAX_PROJECT_TABS {
            return Err(ProjectWorkspaceError::Capacity);
        }
        let mut ids = BTreeSet::new();
        for tab in &saved.tabs {
            if !tab.cwd.is_absolute() {
                return Err(ProjectWorkspaceError::InvalidCheckpoint);
            }
            if let Some(profile) = &tab.profile
                && profile.validate().is_err()
            {
                return Err(ProjectWorkspaceError::InvalidCheckpoint);
            }
            let canonical = normalize_directory(&tab.cwd, &tab.cwd)?;
            if canonical != tab.cwd || directory_id(&canonical) != tab.id || !ids.insert(&tab.id) {
                return Err(ProjectWorkspaceError::InvalidCheckpoint);
            }
        }
        if saved.tabs.is_empty() != saved.active.is_none()
            || saved.active.as_ref().is_some_and(|id| !ids.contains(id))
        {
            return Err(ProjectWorkspaceError::InvalidCheckpoint);
        }
        Ok(Self {
            schema_version: saved.schema_version,
            tabs: saved.tabs,
            active: saved.active,
        })
    }
}

/// Resolve a picker path against its explicit browsing base. Symlinks and
/// `..` refer to their actual filesystem target; process-wide cwd is untouched.
pub fn normalize_directory(selected: &Path, base: &Path) -> Result<PathBuf, ProjectWorkspaceError> {
    if selected.as_os_str().is_empty() {
        return Err(ProjectWorkspaceError::EmptyPath);
    }
    validate_path_text(selected)?;
    let path = if selected.is_absolute() {
        selected.to_path_buf()
    } else {
        if !base.is_absolute() {
            return Err(ProjectWorkspaceError::RelativeBase);
        }
        base.join(selected)
    };
    let canonical = path.canonicalize()?;
    if !canonical.is_dir() {
        return Err(ProjectWorkspaceError::NotDirectory);
    }
    validate_path_text(&canonical)?;
    Ok(canonical)
}

fn validate_path_text(path: &Path) -> Result<(), ProjectWorkspaceError> {
    let text = path.to_str().ok_or(ProjectWorkspaceError::InvalidPath)?;
    if text.len() > MAX_PROJECT_PATH_BYTES || text.chars().any(char::is_control) {
        return Err(ProjectWorkspaceError::InvalidPath);
    }
    Ok(())
}

fn directory_id(cwd: &Path) -> ProjectId {
    let mut hash = Sha256::new();
    hash.update(b"zenpi-project-workspace-v1\0");
    hash.update(cwd.to_str().expect("validated UTF-8 cwd").as_bytes());
    ProjectId(format!("{:x}", hash.finalize()))
}

/// Stable correlation stamped onto admitted work, independent of selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectContext {
    pub project_id: String,
    pub cwd: String,
    pub session_id: String,
}
impl ProjectContext {
    pub fn from_agent(project_id: &str, agent: &crate::core::Agent) -> Self {
        let cwd = agent
            .attachment_workspace_root()
            .unwrap_or_else(|| Path::new(&agent.session().header().cwd));
        // Contexts are shared between TUI/headless owners and survive a
        // restart. Keep the identity canonical so a relative session/header
        // can never make a later request resolve against process cwd.
        let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
        Self {
            project_id: project_id.to_owned(),
            cwd: cwd.display().to_string(),
            session_id: agent.session().session_id().to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct NewSessionPlan {
    remote_identity: Option<(String, String)>,
    context: ProjectContext,
    old_path: PathBuf,
    workspace: ProjectWorkspace,
    sessions: std::collections::BTreeMap<String, PathBuf>,
    checkpoint: OwnerCheckpoint,
    revision: u64,
    request_id: Option<String>,
    fingerprint: String,
    version: u16,
    #[cfg(feature = "remote")]
    remote_workspace: RemoteWorkspaceState,
    subtabs: std::collections::BTreeMap<String, crate::worktree::subtab::SubtabState>,
}

#[derive(Debug)]
pub(crate) struct NewSessionCommit {
    control: Option<OwnerControl>,
    pub(crate) context: ProjectContext,
    pub(crate) path: PathBuf,
    pub(crate) data: serde_json::Value,
    checkpoint: OwnerCheckpoint,
    revision: u64,
    #[cfg(feature = "remote")]
    remote_workspace: RemoteWorkspaceState,
}

impl NewSessionPlan {
    pub(crate) fn execute(
        self,
        agent: &mut crate::core::Agent,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<NewSessionCommit, crate::core::AgentError> {
        use crate::core::AgentError;
        if agent.session().session_id() != self.context.session_id
            || agent
                .session()
                .path()
                .canonicalize()
                .map_err(crate::session::SessionError::from)?
                != self
                    .old_path
                    .canonicalize()
                    .map_err(crate::session::SessionError::from)?
        {
            return Err(AgentError::InvalidTurn(
                "new session request belongs to an old owner".into(),
            ));
        }
        let digest = format!(
            "{:x}",
            Sha256::digest(
                format!(
                    "{}:{}:{}",
                    self.context.session_id,
                    self.request_id.as_deref().unwrap_or("tui"),
                    self.fingerprint
                )
                .as_bytes()
            )
        );
        let mut committed = None;
        agent.new_session_with_commit(&digest, cancelled, |replacement, file| {
            let path = replacement.path().to_path_buf();
            let mut context = self.context.clone();
            context.session_id = replacement.session_id().to_owned();
            let data = serde_json::json!({
                "command":"new", "route":if self.remote_identity.is_some() { "remote" } else { "local" }, "created":true,
                "project_id":context.project_id, "cwd":context.cwd,
                "old_session_id":self.context.session_id, "old_session_path":self.old_path,
                "new_session_id":context.session_id, "new_session_path":path,
            });
            file.append_event(
                replacement,
                serde_json::json!({
                    "type":"session_new_transition", "version":self.version,
                    "request_id":self.request_id, "fingerprint":self.fingerprint,
                    "project":context, "data":data,
                }),
            )?;
            let mut sessions = self.sessions;
            sessions.insert(context.project_id.clone(), path.clone());
            let revision = self
                .revision
                .checked_add(1)
                .ok_or_else(|| AgentError::InvalidTurn("workspace revision exhausted".into()))?;
            #[cfg(feature = "remote")]
            let mut remote_workspace = self.remote_workspace;
            #[cfg(feature = "remote")]
            if let Some((device, owner)) = &self.remote_identity {
                let id = self.request_id.as_deref().ok_or_else(|| {
                    AgentError::InvalidTurn("missing remote new session identity".into())
                })?;
                let receipt = remote_workspace
                    .receipts
                    .iter_mut()
                    .find(|receipt| receipt.device_id == *device && receipt.request_id == id)
                    .ok_or_else(|| {
                        AgentError::InvalidTurn("missing new session reservation".into())
                    })?;
                if receipt.fingerprint != self.fingerprint || !receipt.result.is_null() {
                    return Err(AgentError::InvalidTurn(
                        "new session reservation conflict".into(),
                    ));
                }
                receipt.result = serde_json::json!({"request_id":id,"project_id":context.project_id,
                    "old_session_id":self.context.session_id,"new_session_id":context.session_id,
                    "required_owner":owner,"workspace_revision":revision,
                    "active_project_id":self.workspace.active().map(|tab| tab.id().as_str())});
            }
            let bytes = core_checkpoint(&self.workspace, &sessions, revision, &self.subtabs)
                .map_err(AgentError::InvalidTurn)?;
            file.verify()?;
            if cancelled() {
                return Err(crate::backend::BackendError::Cancelled.into());
            }
            #[cfg(feature = "remote")]
            let remote = self
                .remote_identity
                .is_some()
                .then(|| remote_workspace.to_bytes())
                .transpose()
                .map_err(AgentError::InvalidTurn)?;
            #[cfg(not(feature = "remote"))]
            let remote: Option<Vec<u8>> = None;
            let mut checkpoint = self.checkpoint;
            checkpoint
                .commit(&bytes, remote.as_deref())
                .map_err(AgentError::InvalidTurn)?;
            committed = Some(NewSessionCommit {
                control: None,
                context,
                path,
                data,
                checkpoint,
                revision,
                #[cfg(feature = "remote")]
                remote_workspace,
            });
            Ok(())
        })?;
        let mut committed = committed.expect("successful new session committed its checkpoint");
        committed.control = Some(OwnerControl {
            project: committed.context.project_id.clone(),
            input_port: agent.input_port(),
            approval: agent.approval_coordinator(),
        });
        Ok(committed)
    }
}

/// Actual project runtimes shared by TUI and the owned JSONL host. View labels
/// never enter this map; every key comes from canonical ProjectWorkspace IDs.
/// The handles a host needs to drive one owner: its input mailbox and its
/// approval coordinator.  Both are cheap clones, and both are published when
/// the owner is created rather than discovered later through the owner's
/// execution lock.  That is what keeps a busy owner answerable -- an owner
/// blocked on an approval still holds its own `Mutex<Agent>`, so a host that
/// had to take that lock to reach the coordinator could never answer it.
#[derive(Debug, Clone)]
pub struct OwnerControl {
    /// The project this owner answers for.  Arch owners get their own key in
    /// the control table but still belong to their project, so a host
    /// attributes their requests to the right tab.
    pub project: String,
    pub input_port: crate::input_queue::InputPort,
    pub approval: Option<crate::approval::ApprovalCoordinator>,
}

pub struct ProjectOwnerPool {
    workspace: ProjectWorkspace,
    owners:
        std::collections::BTreeMap<String, std::sync::Arc<std::sync::Mutex<crate::core::Agent>>>,
    sessions: std::collections::BTreeMap<String, PathBuf>,
    overrides: crate::config::ConfigOverrides,
    echo_fixture: bool,
    /// ZS1-180: when the root owner runs with `--auto` (`Never`), every project
    /// owner is prepared with the same auto-approval policy.
    auto_approve: bool,
    session_root: PathBuf,
    initial_session: (String, PathBuf),
    contexts: std::collections::BTreeMap<String, ProjectContext>,
    /// Control handles per project owner, kept in step with `owners`.
    control: std::collections::BTreeMap<String, OwnerControl>,
    checkpoint: Option<OwnerCheckpoint>,
    /// Bumped by every committed workspace change; kept in the project
    /// checkpoint so a build without remote state still advances it.
    revision: u64,
    #[cfg(feature = "remote")]
    remote_workspace: RemoteWorkspaceState,
    #[cfg(feature = "remote")]
    remote_owner: String,
    #[cfg(feature = "remote")]
    pending_remote_receipt: Option<WorkspaceReceipt>,
    subtabs: std::collections::BTreeMap<String, crate::worktree::subtab::SubtabState>,
    #[cfg(feature = "remote")]
    worker_owners: std::collections::BTreeMap<String, crate::worktree::worker::WorkerOwner>,
}

#[cfg(all(test, unix))]
mod checkpoint_file_tests;
#[cfg(all(test, feature = "remote"))]
mod quota_intent_tests;
