//! Single-layer workspace/project/subtab mutations, checkpoint round-trip,
//! layout command bridge, and per-project draft swap for [`TuiState`] (`ZPT-013`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::approval::ApprovalMode;
use crate::project_workspace::{
    MAX_PROJECT_SUBTABS, MAX_PROJECT_TABS, ProjectWorkspace, add_worktree, remove_worktree,
    validate_worktree_removal,
};
use crate::synergy::bento::{
    FocusDirection, LayoutModel, PageViewMode, PaneCapabilities, PaneId, TabId, Visibility,
};
use crate::tui::app::{MAX_MESSAGE_BYTES, TuiEffect, TuiScheduledInput, TuiState};
use crate::tui::approvals::{ApprovalInspectorState, ApprovalItem};
use crate::tui::bento::BentoSlotRecord;
use crate::tui::panes::{live_filter_for_preset, preset_live_panes};
use crate::tui::workspace::{
    MAX_PROJECT_CHECKPOINT_BYTES, PROJECT_STYLES, ProjectIntent, ProjectSavedDraft,
    ProjectSessionCursor, ProjectTabMetadata, SubTab, SubTabKind, inline_token,
};
use crate::worktree::subtab::{HostSubtab, SUBTAB_SCHEMA_VERSION, SubtabKind, SubtabState};

#[derive(Deserialize)]
#[serde(default)]
struct SavedDraftDoc {
    input: String,
    cursor: usize,
    scroll: usize,
    reasoning_folded: bool,
}
impl Default for SavedDraftDoc {
    fn default() -> Self {
        Self {
            input: String::new(),
            cursor: 0,
            scroll: 0,
            reasoning_folded: true,
        }
    }
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct SavedProjectDoc {
    name: String,
    draft: Option<SavedDraftDoc>,
    metadata: Option<ProjectTabMetadata>,
    layout: Option<LayoutModel>,
    subtabs: Option<Vec<SubTab>>,
    active_subtab: Option<usize>,
}
#[derive(Deserialize)]
#[serde(default)]
struct SavedCheckpointDoc {
    schema_version: u64,
    workspace: Option<serde_json::Value>,
    projects: Vec<String>,
    active: usize,
    metadata: BTreeMap<String, ProjectTabMetadata>,
    session_cursors: BTreeMap<String, ProjectSessionCursor>,
    project_state: Vec<SavedProjectDoc>,
    scheduled_inputs: Vec<TuiScheduledInput>,
}
impl Default for SavedCheckpointDoc {
    fn default() -> Self {
        Self {
            schema_version: 3,
            workspace: None,
            projects: Vec::new(),
            active: 0,
            metadata: BTreeMap::new(),
            session_cursors: BTreeMap::new(),
            project_state: Vec::new(),
            scheduled_inputs: Vec::new(),
        }
    }
}

fn next_unique_name(base: &str, existing: &[&str]) -> String {
    let stem = if base.trim().is_empty() {
        "tab"
    } else {
        base.trim()
    };
    if !existing.contains(&stem) {
        return stem.to_owned();
    }
    (2..1024)
        .map(|n| format!("{stem}-{n}"))
        .find(|c| !existing.iter().any(|e| *e == c))
        .unwrap_or_else(|| format!("{stem}-next"))
}
fn isolated_subtab_root(base: &Path, tabs: &[SubTab], name: &str) -> PathBuf {
    let parent = base.join(".zenpi-workspaces");
    let (mut cand, mut n) = (parent.join(name), 1u32);
    while cand.as_path() == base || tabs.iter().any(|t| t.workspace_root() == cand) {
        cand = parent.join(format!("{name}-{n}"));
        n += 1;
    }
    cand
}
fn parse_saved_subtabs(subs: Vec<SubTab>, active_subtab: usize) -> Option<SubtabState> {
    let tabs: Vec<_> = subs
        .into_iter()
        .take(MAX_PROJECT_SUBTABS)
        .filter(|t| !t.name.is_empty() && t.name.len() <= 128)
        .enumerate()
        .map(|(i, t)| HostSubtab {
            id: if i == 0 {
                "main".into()
            } else {
                format!("local-{i}-{}", t.name)
            },
            name: t.name,
            root: PathBuf::from(t.root),
            kind: SubtabKind::from(&t.kind),
            concurrency: t.concurrency.clamp(1, 64),
            profile_override: None,
            residency: None,
        })
        .collect();
    if tabs.is_empty() {
        return None;
    }
    let active_id = tabs[active_subtab.min(tabs.len() - 1)].id.clone();
    Some(SubtabState {
        schema_version: SUBTAB_SCHEMA_VERSION,
        revision: 0,
        tabs,
        active_id,
    })
}

impl TuiState {
    fn mark_chrome(&mut self) -> bool {
        self.workspace.checkpoint_dirty = true;
        let _ = self.workspace.refresh_git_status();
        self.sync_synergy_chrome();
        self.dirty = true;
        true
    }
    pub fn project_tabs(&self) -> &[String] {
        &self.workspace.project_tabs
    }
    pub fn project_tab_count(&self) -> usize {
        self.workspace.project_tabs.len()
    }
    pub fn project_index(&self, name: &str) -> Option<usize> {
        self.workspace.project_index(name)
    }
    pub fn active_project(&self) -> &str {
        self.workspace.active_project()
    }
    pub fn active_project_index(&self) -> usize {
        self.workspace.active_project
    }
    pub fn project_cwd(&self) -> PathBuf {
        self.workspace.project_cwd()
    }
    pub fn project_label(&self, index: usize) -> String {
        self.workspace.project_label(index)
    }
    pub fn project_navigation_model() -> &'static str {
        "top-level tabs are projects; Chat, Files, Approvals, Sessions, Terminal, and Dashboard live inside the active project workspace"
    }
    pub fn open_project_tab(&mut self, name: impl Into<String>) -> bool {
        let name = name.into();
        let t = name.trim();
        let tabs = &self.workspace.project_tabs;
        if t.is_empty()
            || t.len() > 256
            || tabs.len() >= MAX_PROJECT_TABS
            || tabs.iter().any(|x| x == t)
        {
            return false;
        }
        let prev = self.active_project().to_owned();
        self.save_active_project_draft(&prev);
        let id = t.to_owned();
        let at = (self.workspace.active_project + 1).min(self.workspace.project_tabs.len());
        self.workspace.project_tabs.insert(at, id.clone());
        self.workspace
            .project_metadata
            .entry(id.clone())
            .or_default();
        self.workspace.drafts.entry(id.clone()).or_default();
        self.workspace.active_project = at;
        self.load_active_project_draft(&id);
        self.mark_chrome()
    }
    pub fn select_project_tab(&mut self, index: usize) -> bool {
        if index >= self.workspace.project_tabs.len() {
            return false;
        }
        if index == self.workspace.active_project {
            return true;
        }
        let prev = self.active_project().to_owned();
        self.save_active_project_draft(&prev);
        self.workspace.active_project = index;
        let next = self.active_project().to_owned();
        self.load_active_project_draft(&next);
        let _ = self.workspace.refresh_git_status();
        self.sync_synergy_chrome();
        self.dirty = true;
        true
    }
    pub fn close_project_tab(&mut self, name: &str) -> bool {
        let idx = (self.workspace.project_tabs.len() > 1)
            .then(|| self.project_index(name))
            .flatten();
        let Some(idx) = idx else {
            return false;
        };
        let was_active = self.active_project() == name;
        let rm = self.workspace.project_tabs.remove(idx);
        self.workspace.project_metadata.remove(&rm);
        self.workspace.project_session_cursors.remove(&rm);
        self.workspace.host_subtabs.remove(&rm);
        self.workspace.drafts.remove(&rm);
        self.project_approvals.remove(&rm);
        self.composer.remove_project(&rm);
        let len = self.workspace.project_tabs.len();
        if idx < self.workspace.active_project {
            self.workspace.active_project -= 1;
        } else if self.workspace.active_project >= len {
            self.workspace.active_project = len - 1;
        }
        if was_active {
            let next = self.active_project().to_owned();
            self.load_active_project_draft(&next);
        }
        self.mark_chrome()
    }
    pub fn move_project_tab(&mut self, name: &str, target: usize) -> bool {
        let Some(from) = self.project_index(name) else {
            return false;
        };
        let to = target.min(self.workspace.project_tabs.len().saturating_sub(1));
        if from == to {
            return true;
        }
        let active = self.active_project().to_owned();
        let tab = self.workspace.project_tabs.remove(from);
        self.workspace.project_tabs.insert(to, tab);
        if let Some(next) = self.project_index(&active) {
            self.workspace.active_project = next;
        }
        self.mark_chrome()
    }
    pub fn rename_project_tab(&mut self, old: &str, new_name: impl Into<String>) -> bool {
        let new_name = new_name.into();
        let t = new_name.trim();
        let ok =
            !t.is_empty() && t.len() <= 128 && !self.workspace.project_tabs.iter().any(|x| x == t);
        let Some(idx) = ok.then(|| self.project_index(old)).flatten() else {
            return false;
        };
        let nid = t.to_owned();
        self.workspace.project_tabs[idx] = nid.clone();
        macro_rules! rk {
            ($m:expr) => {
                if let Some(v) = $m.remove(old) {
                    $m.insert(nid.clone(), v);
                }
            };
        }
        rk!(self.workspace.project_metadata);
        rk!(self.workspace.project_session_cursors);
        rk!(self.workspace.host_subtabs);
        rk!(self.workspace.drafts);
        rk!(self.project_approvals);
        self.mark_chrome()
    }
    pub fn rename_project_display(&mut self, index: usize, name: &str) -> bool {
        let t = name.trim();
        let key = (!t.is_empty() && t.len() <= 128)
            .then(|| self.workspace.project_tabs.get(index).cloned())
            .flatten();
        let Some(k) = key else {
            return false;
        };
        self.workspace
            .project_metadata
            .entry(k)
            .or_default()
            .display_name = Some(t.to_owned());
        self.mark_chrome()
    }
    pub fn style_project_tab(&mut self, name: &str, style: &str) -> bool {
        let low = style.to_ascii_lowercase();
        if self.project_index(name).is_none() || !PROJECT_STYLES.contains(&low.as_str()) {
            return false;
        }
        self.workspace
            .project_metadata
            .entry(name.to_owned())
            .or_default()
            .style = Some(low);
        (self.workspace.checkpoint_dirty, self.dirty) = (true, true);
        true
    }
    pub fn project_metadata(&self, name: &str) -> Option<&ProjectTabMetadata> {
        self.workspace.project_metadata.get(name)
    }
    pub fn set_project_metadata(&mut self, name: impl Into<String>, m: ProjectTabMetadata) {
        self.workspace.project_metadata.insert(name.into(), m);
        (self.workspace.checkpoint_dirty, self.dirty) = (true, true);
    }
    pub fn set_active_project_metadata(&mut self, m: ProjectTabMetadata) {
        self.set_project_metadata(self.active_project().to_owned(), m);
    }
    pub fn set_project_approval_mode(&mut self, mode: ApprovalMode) {
        let k = self.active_project().to_owned();
        self.workspace
            .project_metadata
            .entry(k)
            .or_default()
            .approval_mode = mode;
        (self.workspace.checkpoint_dirty, self.dirty) = (true, true);
    }
    pub fn set_project_session_cursor(&mut self, project: impl Into<String>, sid: &str, seq: u64) {
        let c = ProjectSessionCursor {
            session_id: sid.to_owned(),
            next_sequence: seq,
        };
        self.workspace
            .project_session_cursors
            .insert(project.into(), c);
    }
    pub fn project_session_cursor(&self, name: &str) -> Option<(&str, u64)> {
        self.workspace
            .project_session_cursors
            .get(name)
            .map(|c| (c.session_id.as_str(), c.next_sequence))
    }

    fn mutate_active_subtab(
        &mut self,
        index: usize,
        sync_chrome: bool,
        op: impl FnOnce(SubtabState, &str) -> Result<SubtabState, String>,
    ) -> bool {
        let p = self.active_project().to_owned();
        let st = self.workspace.ensure_subtabs(&p);
        let Some(id) = st.tabs.get(index).map(|t| t.id.clone()) else {
            return false;
        };
        let Ok(next) = op(st, &id) else {
            return false;
        };
        self.workspace.host_subtabs.insert(p, next);
        if sync_chrome {
            self.mark_chrome()
        } else {
            (self.workspace.checkpoint_dirty, self.dirty) = (true, true);
            true
        }
    }
    pub fn subtabs(&self) -> Vec<SubTab> {
        self.workspace.subtabs_for(self.active_project())
    }
    pub fn active_subtab(&self) -> usize {
        self.workspace.active_subtab_index(self.active_project())
    }
    pub fn subtab_select(&mut self, index: usize) -> bool {
        self.mutate_active_subtab(index, true, |s, id| s.select(id))
    }
    pub fn subtab_rename(&mut self, index: usize, name: &str) -> bool {
        let t = name.trim();
        !t.is_empty()
            && t.len() <= 128
            && self.mutate_active_subtab(index, true, |s, id| s.rename(id, t))
    }
    pub fn set_subtab_concurrency(&mut self, index: usize, value: u16) -> bool {
        self.mutate_active_subtab(index, false, |s, id| {
            s.set_concurrency(id, value.clamp(1, 64))
        })
    }
    pub fn subtab_concurrency(&mut self, index: usize, delta: isize) -> bool {
        let Some(cur) = self.subtabs().get(index).cloned() else {
            return false;
        };
        let next = (isize::from(cur.concurrency as i16) + delta).clamp(1, 64) as u16;
        self.set_subtab_concurrency(index, next)
    }
    pub fn subtab_move(&mut self, index: usize, target: usize) -> bool {
        if index == 0 || target == 0 {
            return false;
        }
        let p = self.active_project().to_owned();
        let st = self.workspace.ensure_subtabs(&p);
        if index >= st.tabs.len() || target >= st.tabs.len() {
            return false;
        }
        if index == target {
            return true;
        }
        let id = st.tabs[index].id.clone();
        let before = st
            .tabs
            .get(if target > index { target + 1 } else { target })
            .map(|t| t.id.as_str());
        let Ok(next) = st.move_before(&id, before) else {
            return false;
        };
        self.workspace.host_subtabs.insert(p, next);
        self.mark_chrome()
    }
    pub fn subtab_add_in_place(&mut self, name: Option<String>) -> bool {
        let p = self.active_project().to_owned();
        let existing = self.workspace.subtabs_for(&p);
        if existing.len() >= MAX_PROJECT_SUBTABS {
            return false;
        }
        let base_str = self
            .workspace
            .project_metadata
            .get(&p)
            .map_or_else(String::new, |m| m.cwd.clone());
        let names: Vec<&str> = existing.iter().map(|t| t.name.as_str()).collect();
        let label = next_unique_name(name.as_deref().unwrap_or("tab"), &names);
        let base = PathBuf::from(&base_str);
        let root = isolated_subtab_root(&base, &existing, &label);
        let mut st = self.workspace.ensure_subtabs(&p);
        if !base_str.trim().is_empty()
            && base.is_dir()
            && std::fs::create_dir_all(&root).is_ok()
            && let (Ok(cb), Ok(cr)) = (base.canonicalize(), root.canonicalize())
            && let Ok(next) = st.add_directory(&p, &cb, &cr, &label)
        {
            self.workspace.host_subtabs.insert(p, next);
            return self.mark_chrome();
        }
        let id = format!("local-{}-{label}", st.tabs.len());
        st.tabs.push(HostSubtab {
            id: id.clone(),
            name: label,
            root,
            kind: SubtabKind::InPlace,
            concurrency: 1,
            profile_override: None,
            residency: None,
        });
        st.active_id = id;
        self.workspace.host_subtabs.insert(p, st);
        self.mark_chrome()
    }
    pub fn subtab_add_worktree(&mut self, name: Option<String>) -> Result<String, String> {
        if self.is_busy() {
            return Err("worktree operation refused while busy".into());
        }
        let p = self.active_project().to_owned();
        let existing = self.workspace.subtabs_for(&p);
        if existing.len() >= MAX_PROJECT_SUBTABS {
            return Err("sub-tab limit reached".into());
        }
        let base_str = self
            .workspace
            .project_metadata
            .get(&p)
            .map_or("", |m| m.cwd.as_str());
        if base_str.trim().is_empty() {
            return Err("worktree requires a project directory".into());
        }
        let base = PathBuf::from(base_str)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let names: Vec<&str> = existing.iter().map(|t| t.name.as_str()).collect();
        let label = next_unique_name(name.as_deref().unwrap_or("wt"), &names);
        let wt_root = base.join(".zenpi-worktrees").join(&label);
        add_worktree(&base, &wt_root, &label)?;
        let next = self
            .workspace
            .ensure_subtabs(&p)
            .plan_worktree(&p, &base, &wt_root, &label)?;
        self.workspace.host_subtabs.insert(p, next);
        self.mark_chrome();
        Ok(label)
    }
    pub fn subtab_close(&mut self, index: usize) -> bool {
        if self.is_busy() {
            self.set_status("worktree close refused while busy");
            return false;
        }
        let p = self.active_project().to_owned();
        let res = (|| -> Result<(), String> {
            if index == 0 {
                return Err("main tab cannot be closed".into());
            }
            let tab = self
                .workspace
                .subtabs_for(&p)
                .get(index)
                .cloned()
                .ok_or("sub-tab not found")?;
            if matches!(tab.kind, SubTabKind::Worktree)
                && let Some(m) = self.workspace.project_metadata.get(&p)
                && !m.cwd.trim().is_empty()
            {
                let (base, wt) = (PathBuf::from(&m.cwd), tab.workspace_root());
                validate_worktree_removal(&base, &wt)?;
                remove_worktree(&base, &wt)?;
            }
            let st = self.workspace.ensure_subtabs(&p);
            let id = st
                .tabs
                .get(index)
                .map(|t| t.id.clone())
                .ok_or("sub-tab not found")?;
            self.workspace
                .host_subtabs
                .insert(p, st.close_secondary(&id)?);
            Ok(())
        })();
        match res {
            Ok(()) => self.mark_chrome(),
            Err(err) => {
                self.set_status(format!("worktree close refused: {err}"));
                false
            }
        }
    }
    pub fn worker_concurrency(&self) -> u16 {
        self.subtabs()
            .get(self.active_subtab())
            .map_or(1, |t| t.concurrency.max(1))
    }
    pub fn active_subtab_root(&self) -> String {
        self.workspace
            .active_subtab_root_path(self.active_project())
            .map_or_else(String::new, |r| r.display().to_string())
    }

    pub fn initialize_project_workspace(
        &mut self,
        agent: &crate::core::Agent,
    ) -> Result<(), String> {
        let cwd = agent
            .attachment_workspace_root()
            .unwrap_or_else(|| Path::new(&agent.session().header().cwd))
            .to_path_buf();
        let (ws, _) = ProjectWorkspace::default()
            .with_directory(Some(&cwd), &cwd)
            .map_err(|e| e.to_string())?;
        let aid = ws
            .active()
            .ok_or("no active project")?
            .id()
            .as_str()
            .to_owned();
        if self.workspace.project_workspace.is_none() {
            let tabs = &self.workspace.project_tabs;
            if tabs.len() == 1 && tabs[0] == "default" {
                self.rename_project_tab("default", aid);
            } else if self.project_index(&aid).is_none() {
                self.open_project_tab(aid);
            }
            self.workspace.project_workspace = Some(ws);
            self.set_active_project_metadata(ProjectTabMetadata::from_session(agent.session()));
        }
        let _ = self.workspace.refresh_git_status();
        self.sync_synergy_chrome();
        Ok(())
    }
    pub fn take_project_intent(&mut self) -> Option<ProjectIntent> {
        self.pending_project_intent.take()
    }

    pub fn project_checkpoint(&self) -> serde_json::Value {
        let sched = serde_json::to_value(&self.scheduled_inputs).unwrap_or_default();
        let (din, dcur) = self.composer.persisted_draft();
        let (scr, fld, aid, w) = (
            self.transcript.offset_from_bottom(),
            !self.transcript.show_reasoning(),
            self.active_project(),
            &self.workspace,
        );
        let projects: Vec<_> = w
            .project_tabs
            .iter()
            .map(|name| {
                let draft = if name == aid {
                    serde_json::json!({"input": din, "cursor": dcur, "scroll": scr, "reasoning_folded": fld})
                } else if let Some(d) = w.drafts.get(name) {
                    serde_json::json!({"input": d.input, "cursor": d.cursor, "scroll": d.scroll, "reasoning_folded": d.reasoning_folded})
                } else {
                    serde_json::Value::Null
                };
                let layout = if name == aid {
                    Some(self.workspace_layout.clone())
                } else {
                    w.drafts.get(name).and_then(|d| d.layout.clone())
                };
                let subs = w.subtabs_for(name);
                let def = subs.len() == 1
                    && subs[0].kind == SubTabKind::Main
                    && subs[0].concurrency == 1;
                serde_json::json!({
                    "name": name, "draft": draft, "metadata": w.project_metadata.get(name),
                    "layout": layout, "subtabs": (!def).then_some(&subs),
                    "active_subtab": (!def).then(|| w.active_subtab_index(name)),
                })
            })
            .collect();
        serde_json::json!({
            "schema_version": 3, "scheduled_inputs": sched, "workspace": w.project_workspace,
            "projects": w.project_tabs, "active": w.active_project, "project_name": aid,
            "metadata": w.project_metadata, "session_cursors": w.project_session_cursors,
            "project_state": projects,
        })
    }

    pub fn restore_project_checkpoint(&mut self, value: &serde_json::Value) -> bool {
        let Ok(raw) = serde_json::to_vec(value) else {
            return false;
        };
        if raw.len() > MAX_PROJECT_CHECKPOINT_BYTES {
            return false;
        }
        let Ok(doc) = serde_json::from_slice::<SavedCheckpointDoc>(&raw) else {
            return false;
        };
        let ws = match doc.workspace.filter(|v| !v.is_null()) {
            Some(v) => match serde_json::to_vec(&v)
                .ok()
                .and_then(|b| ProjectWorkspace::from_json_bytes(&b).ok())
            {
                Some(w) => Some(w),
                None => return false,
            },
            None => None,
        };
        let mut names = Vec::new();
        for n in doc.projects {
            let t = n.trim();
            if !t.is_empty() && !names.iter().any(|x: &String| x == t) {
                names.push(t.to_owned());
            }
        }
        if names.is_empty() || names.len() > MAX_PROJECT_TABS {
            return false;
        }
        if let Some(w) = ws.as_ref() {
            let has_id = |id: &String| w.tabs().iter().any(|t| t.id().as_str() == id);
            let bad_cwd = |t: &crate::project_workspace::ProjectTab| {
                value["metadata"][t.id().as_str()]["cwd"].as_str() != t.cwd().to_str()
            };
            let act_ok =
                names.get(doc.active).map(String::as_str) == w.active().map(|t| t.id().as_str());
            if names.len() != w.tabs().len()
                || !names.iter().all(has_id)
                || !act_ok
                || w.tabs().iter().any(bad_cwd)
            {
                return false;
            }
        }
        let w = &mut self.workspace;
        (w.project_workspace, w.project_tabs) = (ws, names);
        w.active_project = doc.active.min(w.project_tabs.len() - 1);
        (w.project_metadata, w.project_session_cursors) = (doc.metadata, doc.session_cursors);
        w.project_session_cursors.retain(|k, c| {
            w.project_tabs.iter().any(|p| p == k)
                && !c.session_id.is_empty()
                && c.session_id.len() <= 128
        });
        w.host_subtabs.clear();
        w.drafts.clear();
        for n in &w.project_tabs {
            w.project_metadata.entry(n.clone()).or_default();
            w.drafts.entry(n.clone()).or_default();
        }
        let (mut adraft, aname) = ((String::new(), 0usize, true), w.active_project().to_owned());
        for e in doc.project_state {
            if !w.project_tabs.iter().any(|p| p == &e.name) {
                continue;
            }
            if let Some(d) = e.draft {
                let cur = d.cursor.min(d.input.len());
                if let Some(sv) = w.drafts.get_mut(&e.name) {
                    (sv.scroll, sv.reasoning_folded) = (d.scroll, d.reasoning_folded);
                    if d.input.len() <= MAX_MESSAGE_BYTES {
                        (sv.input, sv.cursor) = (d.input.clone(), cur);
                    }
                }
                if e.name == aname && d.input.len() <= MAX_MESSAGE_BYTES {
                    adraft = (d.input, cur, d.reasoning_folded);
                }
            }
            if doc.schema_version >= 3
                && let Some(l) = e.layout
                && let Some(sv) = w.drafts.get_mut(&e.name)
            {
                sv.layout = Some(l);
            }
            if w.project_workspace.is_none()
                && let Some(m) = e.metadata
            {
                w.project_metadata.insert(e.name.clone(), m);
            }
            if let Some(st) = e
                .subtabs
                .and_then(|s| parse_saved_subtabs(s, e.active_subtab.unwrap_or(0)))
            {
                w.host_subtabs.insert(e.name, st);
            }
        }
        self.scheduled_inputs = doc
            .scheduled_inputs
            .into_iter()
            .map(|mut e| {
                e.interrupted = true;
                e
            })
            .collect();
        self.composer.switch_project(&aname);
        self.composer.set_text_and_cursor(adraft.0, adraft.1);
        self.workspace_layout = match self
            .workspace
            .drafts
            .get(&aname)
            .and_then(|d| d.layout.clone())
        {
            Some(l) => {
                self.workspace_layouts.insert(l.tab, l.clone());
                l
            }
            None => LayoutModel::new(TabId::Project),
        };
        if self.transcript.show_reasoning() == adraft.2 {
            let _ = self.transcript.toggle_reasoning();
        }
        self.draft_epoch = self.draft_epoch.saturating_add(1);
        let _ = self.workspace.refresh_git_status();
        self.sync_synergy_chrome();
        self.dirty = true;
        true
    }

    pub fn project_checkpoint_dirty(&self) -> bool {
        self.workspace.checkpoint_dirty
    }
    pub fn clear_project_checkpoint_dirty(&mut self) {
        self.workspace.checkpoint_dirty = false;
    }
    pub(crate) fn checkpoint_result(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                (
                    self.workspace.checkpoint_dirty,
                    self.workspace.checkpoint_error,
                ) = (false, None)
            }
            Err(err) => {
                self.workspace.checkpoint_error = Some(inline_token(&err, 160));
                self.dirty = true;
            }
        }
    }

    // --- Layout & Pane command bridge ---

    pub fn workspace_tab(&self) -> TabId {
        self.workspace_layout.tab
    }
    pub fn active_project_workspace(&self) -> &LayoutModel {
        &self.workspace_layout
    }
    pub fn workspace_layout(&self) -> &LayoutModel {
        &self.workspace_layout
    }
    pub fn restore_workspace_layouts<I: IntoIterator<Item = LayoutModel>>(&mut self, layouts: I) {
        for m in layouts {
            if m.tab == self.workspace_layout.tab {
                self.workspace_layout = m.clone();
            }
            self.workspace_layouts.insert(m.tab, m);
        }
        self.dirty = true;
    }
    pub fn layout_dirty(&self) -> bool {
        self.layout_dirty
    }
    pub fn clear_layout_dirty(&mut self) {
        self.layout_dirty = false;
    }
    pub fn layout_reset_tabs(&self) -> Vec<TabId> {
        self.layout_reset_tabs.clone()
    }
    pub fn clear_layout_reset_tabs(&mut self) {
        self.layout_reset_tabs.clear();
    }
    pub fn request_layout_save(&mut self) {
        self.layout_dirty = true;
        self.push_effect(TuiEffect::SaveLayout);
    }
    pub fn workspace_viewport(&self) -> (u16, u16) {
        self.last_viewport
    }
    pub fn set_workspace_tab(&mut self, tab: TabId) {
        let prev = self.workspace_layout.tab;
        self.workspace_layouts
            .insert(prev, self.workspace_layout.clone());
        self.workspace_layout = self
            .workspace_layouts
            .entry(tab)
            .or_insert_with(|| LayoutModel::new(tab))
            .clone();
        let caps = PaneCapabilities {
            browser: false,
            terminal: true,
        };
        for &(pid, kind) in preset_live_panes(tab) {
            self.panes.register(pid.as_str(), kind);
            self.shell
                .bento
                .register_slot(BentoSlotRecord::new(pid.as_str(), kind.title()));
        }
        self.shell
            .bento
            .set_live_filter(Some(live_filter_for_preset(tab, caps)));
        self.shell.set_preset_kind(tab);
        self.shell.switch_mode(PageViewMode::Preset);
        self.dirty = true;
    }
    pub fn reset_workspace_layout(&mut self) {
        let tab = self.workspace_layout.tab;
        self.workspace_layout = LayoutModel::new(tab);
        self.workspace_layouts
            .insert(tab, self.workspace_layout.clone());
        if !self.layout_reset_tabs.contains(&tab) {
            self.layout_reset_tabs.push(tab);
        }
        (self.layout_dirty, self.dirty) = (true, true);
    }
    pub fn focus_next_workspace_pane(&mut self) -> Option<PaneId> {
        let next = self
            .workspace_layout
            .focus_next(self.last_viewport.0, self.last_viewport.1);
        if next.is_some() {
            (self.layout_dirty, self.dirty) = (true, true);
        }
        next
    }
    pub fn adjust_workspace_split(&mut self, dir: FocusDirection) -> bool {
        let ok = self.workspace_layout.adjust_focused_split(
            dir,
            self.last_viewport.0,
            self.last_viewport.1,
        );
        if ok {
            (self.layout_dirty, self.dirty) = (true, true);
        }
        ok
    }
    pub fn focus_workspace_pane(&mut self, pane: PaneId) -> bool {
        let (w, h) = self.last_viewport;
        if !self.workspace_layout.focusable_panes(w, h).contains(&pane) {
            return false;
        }
        self.workspace_layout.set_focused(Some(pane));
        if let Some(k) = self.panes.kind_of(pane.as_str()) {
            let slot = k.canonical_slot_id();
            if self.shell.bento.freeform.slots().iter().any(|s| s == slot) {
                let _ = self.shell.bento.freeform.set_focus(slot);
            }
        }
        self.dirty = true;
        true
    }
    pub fn set_workspace_pane_collapsed(&mut self, pane: PaneId, collapsed: bool) -> bool {
        let was = self.workspace_layout.collapsed.contains(&pane);
        self.workspace_layout.set_collapsed(pane, collapsed);
        let chg = was != self.workspace_layout.collapsed.contains(&pane);
        if chg {
            (self.layout_dirty, self.dirty) = (true, true);
        }
        chg
    }
    pub fn toggle_workspace_pane(&mut self, pane: PaneId) -> Option<bool> {
        let snap = self
            .workspace_layout
            .compute(self.last_viewport.0, self.last_viewport.1);
        snap.pane(pane)
            .filter(|p| p.visibility != Visibility::Unavailable)?;
        let next = self.workspace_layout.toggle_collapsed(pane);
        (self.layout_dirty, self.dirty) = (true, true);
        Some(next)
    }
    pub fn workspace_layout_summary(&self) -> serde_json::Value {
        let snap = self
            .workspace_layout
            .compute(self.last_viewport.0, self.last_viewport.1);
        let vis: Vec<_> = snap.visible_panes().map(|p| p.id).collect();
        serde_json::json!({
            "mode": self.shell.mode(), "preset": self.shell.preset_kind().as_str(),
            "tab": self.workspace_layout.tab, "ratios": self.workspace_layout.ratios,
            "focused": self.workspace_layout.focused, "collapsed": self.workspace_layout.collapsed,
            "breakpoint": snap.breakpoint, "visible_panes": vis, "layout_dirty": self.layout_dirty,
        })
    }

    // --- Draft swap helpers ---

    fn save_active_project_draft(&mut self, project: &str) {
        self.transcript
            .ensure_layout(self.transcript.last_wrap_width(), self.shell.theme());
        self.workspace.drafts.insert(
            project.to_owned(),
            ProjectSavedDraft {
                input: self.composer.text().to_owned(),
                cursor: self.composer.cursor_byte(),
                messages: self.transcript.snapshot_messages(),
                scroll: self.transcript.offset_from_bottom(),
                busy: self.busy,
                status: self.status.clone(),
                reasoning_folded: !self.transcript.show_reasoning(),
                session_snapshot: self.session_snapshot.clone(),
                layout: Some(self.workspace_layout.clone()),
                presets: self.workspace_layouts.clone(),
            },
        );
    }
    fn load_active_project_draft(&mut self, project: &str) {
        self.composer.switch_project(project);
        let d = self
            .workspace
            .drafts
            .get(project)
            .cloned()
            .unwrap_or_default();
        if self.composer.text().is_empty() && !d.input.is_empty() {
            self.composer.set_text_and_cursor(d.input, d.cursor);
        }
        self.transcript.restore_messages(d.messages);
        self.transcript.set_offset_from_bottom(d.scroll);
        if self.transcript.show_reasoning() == d.reasoning_folded {
            let _ = self.transcript.toggle_reasoning();
        }
        self.busy = d.busy;
        self.status = if d.status.is_empty() {
            "Ready".into()
        } else {
            d.status
        };
        self.session_snapshot = d.session_snapshot;
        if let Some(l) = d.layout {
            self.workspace_layout = l;
        }
        if !d.presets.is_empty() {
            self.workspace_layouts = d.presets;
        }
        self.approvals = ApprovalInspectorState::new();
        self.dismissed_request_id = None;
        if let Some(reqs) = self.project_approvals.get(project) {
            for r in reqs {
                self.approvals
                    .push_item(ApprovalItem::from_request(r, Some(project.to_owned())));
            }
        }
        self.refresh_background_approval_count();
        self.sync_composer_busy();
        self.sync_status_toast();
    }
}
