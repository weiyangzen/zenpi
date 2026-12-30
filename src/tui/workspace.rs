//! Authoritative workspace, project tab, and worktree/subtab data model (`ZPT-013`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::approval::ApprovalMode;
use crate::project_workspace::ProjectWorkspace;
use crate::session::SessionStore;
use crate::synergy::bento::{LayoutModel, TabId};
use crate::synergy::btw_contract::BtwStatus;
use crate::synergy::profile::{GlobalProfileDefaults, HibernatablePageBuffers, ProjectTabProfile};
use crate::synergy::{ConnectionPhase, RemoteHostSummary};
use crate::tui::chrome::{ChromePage, ChromePageKind, ChromeWorkspace};
use crate::tui::rail::{RailMachine, RailMachineHealth, RailWorkspace};
use crate::tui::theme::{Attention, StatusTone};
use crate::tui::transcript::TranscriptMessage;
use crate::worktree::subtab::{HostSubtab, SUBTAB_SCHEMA_VERSION, SubtabKind, SubtabState};

pub const MAX_PROJECT_CHECKPOINT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SESSION_PANE_RECORDS: usize = 32;
pub const PROJECT_STYLES: [&str; 7] =
    ["cyan", "green", "yellow", "magenta", "blue", "red", "white"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubTabKind {
    Main,
    Worktree,
    InPlace,
}
impl From<SubtabKind> for SubTabKind {
    fn from(k: SubtabKind) -> Self {
        match k {
            SubtabKind::Main => Self::Main,
            SubtabKind::Worktree => Self::Worktree,
            SubtabKind::InPlace => Self::InPlace,
        }
    }
}
impl From<&SubTabKind> for SubtabKind {
    fn from(k: &SubTabKind) -> Self {
        match k {
            SubTabKind::Main => Self::Main,
            SubTabKind::Worktree => Self::Worktree,
            SubTabKind::InPlace => Self::InPlace,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubTab {
    pub name: String,
    pub root: String,
    pub kind: SubTabKind,
    #[serde(default = "one_u16")]
    pub concurrency: u16,
}
const fn one_u16() -> u16 {
    1
}
impl SubTab {
    pub fn is_isolated(&self) -> bool {
        !matches!(self.kind, SubTabKind::Main)
    }
    pub fn workspace_root(&self) -> PathBuf {
        PathBuf::from(&self.root)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProjectTabMetadata {
    pub cwd: String,
    pub session_path: Option<String>,
    pub approval_mode: ApprovalMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}
impl ProjectTabMetadata {
    pub fn from_session(s: &SessionStore) -> Self {
        Self {
            cwd: s.header().cwd.clone(),
            session_path: Some(s.path().display().to_string()),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPaneSnapshot {
    session_id: String,
    journal_next_sequence: u64,
    active_leaf: Option<String>,
    turn_count: usize,
    timeline: Vec<String>,
    earlier_records: usize,
}
impl SessionPaneSnapshot {
    pub fn from_session(s: &SessionStore) -> Self {
        let recs = s.records();
        let start = recs.len().saturating_sub(MAX_SESSION_PANE_RECORDS);
        let timeline = recs[start..]
            .iter()
            .map(|r| {
                let v = r.value();
                let lbl = if r.kind == "event" {
                    v["event"]["type"].as_str().unwrap_or("event")
                } else {
                    r.kind.as_str()
                };
                format!("{} {}", r.sequence, inline_token(lbl, 64))
            })
            .collect();
        Self {
            session_id: inline_token(s.session_id(), 128),
            journal_next_sequence: s.next_sequence(),
            active_leaf: s.active_tree_leaf().map(str::to_owned),
            turn_count: s.turns().len(),
            timeline,
            earlier_records: start,
        }
    }
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub fn active_leaf(&self) -> Option<&str> {
        self.active_leaf.as_deref()
    }
    pub const fn journal_next_sequence(&self) -> u64 {
        self.journal_next_sequence
    }
    pub fn timeline(&self) -> &[String] {
        &self.timeline
    }
    pub const fn earlier_records(&self) -> usize {
        self.earlier_records
    }
    pub const fn turn_count(&self) -> usize {
        self.turn_count
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectIntent {
    Open(PathBuf),
    Select(usize),
    Close(String),
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ProjectSessionCursor {
    pub session_id: String,
    pub next_sequence: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct ProjectSavedDraft {
    pub input: String,
    pub cursor: usize,
    pub messages: Vec<TranscriptMessage>,
    pub scroll: usize,
    pub busy: bool,
    pub status: String,
    pub reasoning_folded: bool,
    pub session_snapshot: Option<SessionPaneSnapshot>,
    pub layout: Option<LayoutModel>,
    pub presets: BTreeMap<TabId, LayoutModel>,
}
impl Default for ProjectSavedDraft {
    fn default() -> Self {
        Self {
            input: String::new(),
            cursor: 0,
            messages: Vec::new(),
            scroll: 0,
            busy: false,
            status: String::new(),
            reasoning_folded: true,
            session_snapshot: None,
            layout: None,
            presets: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiBtwPaneState {
    pub request_id: String,
    pub question: String,
    pub status: BtwStatus,
    pub answer: String,
    pub error: Option<String>,
    pub shared_prefix_extents: usize,
    pub shared_prefix_bytes: usize,
    pub pinned: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct WorkspaceStore {
    pub project_workspace: Option<ProjectWorkspace>,
    pub project_tabs: Vec<String>,
    pub active_project: usize,
    pub project_metadata: BTreeMap<String, ProjectTabMetadata>,
    pub project_session_cursors: BTreeMap<String, ProjectSessionCursor>,
    pub host_subtabs: BTreeMap<String, SubtabState>,
    pub drafts: BTreeMap<String, ProjectSavedDraft>,
    pub git_cache: Option<(PathBuf, Option<(String, bool)>)>,
    pub checkpoint_dirty: bool,
    pub checkpoint_error: Option<String>,
    pub global_profile: GlobalProfileDefaults,
    pub tab_profiles: BTreeMap<String, ProjectTabProfile>,
    pub named_profiles: BTreeMap<String, ProjectTabProfile>,
    pub page_buffers: BTreeMap<(String, String), HibernatablePageBuffers>,
    pub active_btw: BTreeMap<(String, String), TuiBtwPaneState>,
    pub last_btw_answer: Option<String>,
    pub confirmed_pages: BTreeSet<(String, String)>,
}
impl Default for WorkspaceStore {
    fn default() -> Self {
        let mut project_metadata = BTreeMap::new();
        project_metadata.insert("default".into(), ProjectTabMetadata::default());
        Self {
            project_workspace: None,
            project_tabs: vec!["default".into()],
            active_project: 0,
            project_metadata,
            project_session_cursors: BTreeMap::new(),
            host_subtabs: BTreeMap::new(),
            drafts: BTreeMap::new(),
            git_cache: None,
            checkpoint_dirty: false,
            checkpoint_error: None,
            global_profile: GlobalProfileDefaults::default(),
            tab_profiles: BTreeMap::new(),
            named_profiles: BTreeMap::new(),
            page_buffers: BTreeMap::new(),
            active_btw: BTreeMap::new(),
            last_btw_answer: None,
            confirmed_pages: BTreeSet::new(),
        }
    }
}

impl WorkspaceStore {
    pub fn active_project(&self) -> &str {
        self.project_tabs
            .get(self.active_project)
            .map_or("default", String::as_str)
    }
    pub fn project_index(&self, name: &str) -> Option<usize> {
        self.project_tabs.iter().position(|t| t == name)
    }
    pub fn project_cwd(&self) -> PathBuf {
        let k = self.active_project();
        if let Some(r) = self
            .active_subtab_root_path(k)
            .filter(|p| !p.as_os_str().is_empty())
        {
            return r;
        }
        let m = self
            .project_metadata
            .get(k)
            .filter(|m| !m.cwd.trim().is_empty());
        m.map(|m| PathBuf::from(&m.cwd))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }
    pub fn refresh_git_status(&mut self) -> Option<(String, bool)> {
        let cwd = self.project_cwd();
        if let Some((cached, val)) = self.git_cache.as_ref()
            && *cached == cwd
        {
            return val.clone();
        }
        let val = if !cwd.as_os_str().is_empty() && cwd.is_dir() {
            let (branch, dirty) = crate::tui::solo::view::detect_git_branch_dirty(&cwd);
            branch.map(|b| (b, dirty))
        } else {
            None
        };
        self.git_cache = Some((cwd, val.clone()));
        val
    }
    pub fn project_label(&self, index: usize) -> String {
        let Some(id) = self.project_tabs.get(index) else {
            return "default".into();
        };
        if let Some(m) = self.project_metadata.get(id) {
            if let Some(d) = m.display_name.as_deref().filter(|s| !s.trim().is_empty()) {
                return d.to_owned();
            }
            if let Some(r) = m.source.as_deref().and_then(|s| s.strip_prefix("ssh:")) {
                return r.trim().to_owned();
            }
            let p = Path::new(&m.cwd);
            if !m.cwd.trim().is_empty()
                && let Some(nm) = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
            {
                let dup =
                    self.project_tabs.iter().enumerate().any(|(i, o)| {
                        i != index
                            && self.project_metadata.get(o).and_then(|x| {
                                Path::new(&x.cwd).file_name().and_then(|s| s.to_str())
                            }) == Some(nm)
                    });
                let par = dup.then(|| {
                    p.parent()
                        .and_then(Path::file_name)
                        .and_then(|s| s.to_str())
                });
                return match par.flatten().filter(|s| !s.is_empty()) {
                    Some(par) => format!("{nm} ({par})"),
                    None => nm.to_owned(),
                };
            }
        }
        let wt = self.project_workspace.as_ref().and_then(|w| {
            w.tabs()
                .iter()
                .find(|t| t.id().as_str() == id)
                .map(|t| t.title().to_owned())
        });
        wt.unwrap_or_else(|| id.clone())
    }
    pub fn ensure_subtabs(&mut self, project: &str) -> SubtabState {
        if let Some(st) = self.host_subtabs.get(project) {
            return st.clone();
        }
        let cwd = self
            .project_metadata
            .get(project)
            .map_or("", |m| m.cwd.as_str());
        let root = PathBuf::from(cwd);
        let st = (!cwd.trim().is_empty())
            .then(|| root.canonicalize().ok())
            .flatten()
            .and_then(|c| SubtabState::main(project, &c).ok())
            .unwrap_or_else(|| SubtabState {
                schema_version: SUBTAB_SCHEMA_VERSION,
                revision: 0,
                tabs: vec![HostSubtab {
                    id: "main".into(),
                    name: "main".into(),
                    root,
                    kind: SubtabKind::Main,
                    concurrency: 1,
                    profile_override: None,
                    residency: None,
                }],
                active_id: "main".into(),
            });
        self.host_subtabs.insert(project.to_owned(), st.clone());
        st
    }
    pub fn subtabs_for(&self, project: &str) -> Vec<SubTab> {
        if let Some(st) = self.host_subtabs.get(project) {
            return st
                .tabs
                .iter()
                .map(|t| SubTab {
                    name: t.name.clone(),
                    root: t.root.display().to_string(),
                    kind: SubTabKind::from(t.kind.clone()),
                    concurrency: t.concurrency,
                })
                .collect();
        }
        let root = self
            .project_metadata
            .get(project)
            .map_or_else(String::new, |m| m.cwd.clone());
        vec![SubTab {
            name: "main".into(),
            root,
            kind: SubTabKind::Main,
            concurrency: 1,
        }]
    }
    pub fn active_subtab_index(&self, project: &str) -> usize {
        self.host_subtabs
            .get(project)
            .and_then(|st| st.tabs.iter().position(|t| t.id == st.active_id))
            .unwrap_or(0)
    }
    pub fn active_subtab_root_path(&self, project: &str) -> Option<PathBuf> {
        self.subtabs_for(project)
            .get(self.active_subtab_index(project))
            .map(SubTab::workspace_root)
    }
    pub fn set_host_subtabs(&mut self, project: &str, state: SubtabState) {
        self.host_subtabs.insert(project.to_owned(), state);
    }
    pub fn project_chrome_parts(
        &self,
        hosts: &[RemoteHostSummary],
        approvals: impl Fn(usize) -> usize,
    ) -> (Vec<ChromeWorkspace>, usize, Vec<ChromePage>, usize, String) {
        let n = self.project_tabs.len();
        let ws = self
            .project_tabs
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let ssh = self.project_ssh_host(id);
                let phase = ssh.as_deref().and_then(|h| {
                    hosts
                        .iter()
                        .find(|r| r.alias == h || r.host == h || r.id == h)
                        .map(|r| r.phase)
                });
                ChromeWorkspace {
                    id: id.clone(),
                    label: self.project_label(i),
                    accent_index: i,
                    ssh_host: ssh,
                    connection_phase: phase,
                    env_tag: None,
                    attention_count: approvals(i),
                    closable: n > 1,
                }
            })
            .collect();
        let (aid, git) = (
            self.active_project(),
            self.git_cache.as_ref().and_then(|(_, v)| v.clone()),
        );
        let act_i = self.active_subtab_index(aid);
        let pages = self
            .subtabs_for(aid)
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                let kind = match t.kind {
                    SubTabKind::Main => ChromePageKind::Main,
                    SubTabKind::Worktree => ChromePageKind::Worktree,
                    SubTabKind::InPlace => ChromePageKind::Term,
                };
                let (branch, dirty) = match (&t.kind, i == act_i, &git) {
                    (SubTabKind::Worktree, _, _) => (Some(t.name.clone()), false),
                    (_, true, Some((b, d))) => (Some(b.clone()), *d),
                    _ => (None, false),
                };
                ChromePage {
                    id: format!("subtab-{i}"),
                    label: t.name,
                    kind,
                    branch,
                    dirty,
                    status: StatusTone::Idle,
                    attention_count: 0,
                    closable: !matches!(t.kind, SubTabKind::Main),
                }
            })
            .collect();
        let cwd = self
            .project_metadata
            .get(aid)
            .map_or_else(String::new, |m| m.cwd.clone());
        (ws, self.active_project, pages, act_i, cwd)
    }
    pub fn project_rail_parts(
        &self,
        hosts: &[RemoteHostSummary],
        approvals: impl Fn(&str) -> usize,
        busy: Option<&str>,
    ) -> (Vec<RailMachine>, Vec<RailWorkspace>) {
        use {ConnectionPhase as P, RailMachineHealth as H};
        let mut machines = vec![RailMachine {
            id: "local".into(),
            label: "Local".into(),
            health: H::Online,
            collapsed: false,
        }];
        for h in hosts {
            let health = match h.phase {
                P::Connected => H::Online,
                P::Connecting | P::Handshaking | P::Reconnecting { .. } => H::Reconnecting,
                P::HostKeyPrompt => H::AuthRequired,
                P::Failed => H::Error,
                P::Disconnected => H::Offline,
            };
            machines.push(RailMachine {
                id: h.alias.clone(),
                label: h.alias.clone(),
                health,
                collapsed: false,
            });
        }
        let (mut out, ap) = (Vec::new(), self.active_project());
        let mk = |id, mid, label, branch, attention, wt, linked, active| RailWorkspace {
            id,
            machine_id: mid,
            label,
            branch,
            attention,
            worktree_key: wt,
            is_linked_worktree: linked,
            active,
            ..RailWorkspace::default()
        };
        for (i, id) in self.project_tabs.iter().enumerate() {
            let mid = self.project_ssh_host(id).unwrap_or_else(|| "local".into());
            let att = if approvals(id) > 0 {
                Attention::Blocked
            } else if busy == Some(id.as_str()) {
                Attention::Working
            } else {
                Attention::IdleSeen
            };
            let (subs, act) = (self.subtabs_for(id), self.active_subtab_index(id));
            let wt = (subs.len() > 1).then(|| id.clone());
            out.push(mk(
                id.clone(),
                mid.clone(),
                self.project_label(i),
                None,
                att,
                wt.clone(),
                false,
                id == ap && act == 0,
            ));
            for (si, s) in subs.iter().enumerate().skip(1) {
                let br = matches!(s.kind, SubTabKind::Worktree).then(|| s.name.clone());
                out.push(mk(
                    format!("{id}::subtab::{si}"),
                    mid.clone(),
                    s.name.clone(),
                    br,
                    Attention::IdleSeen,
                    wt.clone(),
                    true,
                    id == ap && act == si,
                ));
            }
        }
        (machines, out)
    }
    fn project_ssh_host(&self, id: &str) -> Option<String> {
        let host = self
            .project_metadata
            .get(id)?
            .source
            .as_deref()?
            .strip_prefix("ssh:")?
            .trim();
        (!host.is_empty()).then(|| host.to_owned())
    }
}

#[derive(Debug, Default)]
pub(crate) struct TuiLayoutPersistence {
    paths: Option<crate::config::ConfigPaths>,
    profile: Option<String>,
    pub disabled: bool,
}
fn err_s(e: impl std::fmt::Display) -> String {
    e.to_string()
}
impl TuiLayoutPersistence {
    pub fn discover(req: Option<String>) -> Self {
        let Ok(paths) = crate::config::ConfigPaths::discover() else {
            return Self::default();
        };
        let profile = req.or_else(|| {
            let c = std::env::var("ZENPI_PROFILE").ok().or_else(|| {
                crate::config::load_config(&paths)
                    .ok()
                    .and_then(|c| c.default_profile)
            })?;
            let ok = !c.is_empty()
                && c.len() <= 128
                && c.chars()
                    .all(|x| x.is_ascii_alphanumeric() || matches!(x, '_' | '-'));
            ok.then_some(c)
        });
        Self {
            paths: Some(paths),
            profile,
            disabled: false,
        }
    }
    pub fn restore(&self, state: &mut crate::tui::TuiState) -> Result<(), String> {
        let Some(paths) = self.paths.as_ref() else {
            return Ok(());
        };
        let prefs = crate::config::load_layout_preferences(paths).map_err(err_s)?;
        state.restore_workspace_layouts([prefs
            .model_for(self.profile.as_deref(), TabId::Project)
            .map_err(err_s)?]);
        let path = paths.project_tabs_path();
        if !path.try_exists().map_err(err_s)? {
            return Ok(());
        }
        use std::io::Read;
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let file = opts.open(&path).map_err(err_s)?;
        if !file.metadata().map_err(err_s)?.is_file() {
            return Err("project checkpoint must be a regular file".into());
        }
        let mut bytes = Vec::new();
        file.take((MAX_PROJECT_CHECKPOINT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(err_s)?;
        if bytes.len() > MAX_PROJECT_CHECKPOINT_BYTES {
            return Err("project checkpoint too large".into());
        }
        let val = serde_json::from_slice(&bytes)
            .map_err(|e| format!("invalid project checkpoint: {e}"))?;
        if !state.restore_project_checkpoint(&val) {
            return Err("invalid project checkpoint".into());
        }
        Ok(())
    }
    pub fn save(&mut self, state: &crate::tui::TuiState) -> Result<(), String> {
        let Some(paths) = (!self.disabled).then_some(self.paths.as_ref()).flatten() else {
            return Ok(());
        };
        let mut prefs = crate::config::load_layout_preferences(paths).map_err(err_s)?;
        let (mut chg, resets) = (false, state.layout_reset_tabs());
        for tab in resets.iter().copied() {
            chg |= prefs
                .reset_tab(self.profile.as_deref(), tab)
                .map_err(err_s)?;
        }
        let active = state.active_project_workspace().clone();
        if !resets.contains(&active.tab) {
            chg |= prefs
                .set_model(self.profile.as_deref(), &active)
                .map_err(err_s)?;
        }
        if chg {
            crate::config::save_layout_preferences(paths, &prefs).map_err(err_s)?;
        }
        self.save_project_checkpoint(state)
    }
    pub fn save_project_checkpoint(&self, state: &crate::tui::TuiState) -> Result<(), String> {
        let Some(paths) = self.paths.as_ref() else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(&state.project_checkpoint()).map_err(err_s)?;
        if bytes.len() > MAX_PROJECT_CHECKPOINT_BYTES {
            return Err(format!(
                "project checkpoint exceeds {MAX_PROJECT_CHECKPOINT_BYTES} bytes"
            ));
        }
        let path = paths.project_tabs_path();
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).map_err(err_s)?;
        }
        crate::config::atomic_write_if_changed(&path, &bytes)
            .map(|_| ())
            .map_err(err_s)
    }
    pub fn disable(&mut self) {
        self.disabled = true;
    }
}

pub(crate) fn truncate_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
pub(crate) fn inline_token(value: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        let next = if ch.is_control() { ' ' } else { ch };
        if out.len() + next.len_utf8() > max_bytes {
            break;
        }
        out.push(next);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use crate::tui::TuiState;
    #[test]
    fn workspace_store_projects_chrome_rail_and_checkpoint_round_trip() {
        let mut s = TuiState::default();
        assert!(s.open_project_tab("alpha") && s.rename_project_display(1, "Alpha Core"));
        assert!(s.subtab_add_in_place(Some("scratch".into())));
        let (ws, aw, pg, ap, _) = s.workspace.project_chrome_parts(&[], |_| 0);
        assert_eq!((ws.len(), aw, ws[1].label.as_str()), (2, 1, "Alpha Core"));
        assert_eq!((pg.len(), ap, pg[1].label.as_str()), (2, 1, "scratch"));
        let (m, rw) = s.workspace.project_rail_parts(&[], |_| 0, Some("alpha"));
        assert!(
            m.len() == 1
                && rw
                    .iter()
                    .any(|w| w.is_linked_worktree && w.label == "scratch")
        );
        s.set_input("draft text");
        let mut r = TuiState::default();
        assert!(r.restore_project_checkpoint(&s.project_checkpoint()));
        assert_eq!(
            (r.input(), r.active_project(), r.subtabs().len()),
            ("draft text", "alpha", 2)
        );
    }
}
