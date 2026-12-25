//! Public-API unit tests for `zenpi::project_workspace`.

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use tempfile::tempdir;
use zenpi::{
    core::Agent,
    project_workspace::{
        MAX_PROJECT_PATH_BYTES, MAX_PROJECT_SUBTABS, MAX_PROJECT_TABS, MAX_PROJECT_WORKSPACE_BYTES,
        OpenOutcome, PROJECT_WORKSPACE_SCHEMA_VERSION, ProjectOwnerPool, ProjectWorkspace,
        ProjectWorkspaceError, normalize_directory,
    },
    session::SessionStore,
    worktree::subtab::SubtabState,
};

#[test]
fn project_workspace_roundtrip_and_selection_invariants() {
    let temp = tempdir().unwrap();
    let dir_a = temp.path().join("alpha");
    let dir_b = temp.path().join("beta");
    fs::create_dir(&dir_a).unwrap();
    fs::create_dir(&dir_b).unwrap();

    let base = ProjectWorkspace::default();
    let (ws1, out1) = base.with_directory(Some(&dir_a), temp.path()).unwrap();
    let id_a = match out1 {
        OpenOutcome::Opened(id) => id,
        other => panic!("expected Opened, got {other:?}"),
    };
    let (ws2, out2) = ws1.with_directory(Some(&dir_b), temp.path()).unwrap();
    let id_b = match out2 {
        OpenOutcome::Opened(id) => id,
        other => panic!("expected Opened, got {other:?}"),
    };
    assert_ne!(id_a, id_b);
    assert_eq!(ws2.tabs().len(), 2);
    assert_eq!(ws2.active().unwrap().id(), &id_b);

    let switched = ws2.with_active(&id_a).unwrap();
    assert_eq!(switched.active().unwrap().id(), &id_a);

    let encoded = switched.to_json_bytes().unwrap();
    assert!(encoded.len() <= MAX_PROJECT_WORKSPACE_BYTES);
    let decoded = ProjectWorkspace::from_json_bytes(&encoded).unwrap();
    assert_eq!(decoded, switched);

    let closed = decoded.without_project(&id_a).unwrap();
    assert_eq!(closed.tabs().len(), 1);
    assert_eq!(closed.active().unwrap().id(), &id_b);
    assert!(matches!(
        closed.without_project(&id_b),
        Err(ProjectWorkspaceError::LastProject)
    ));
}

#[test]
fn normalize_directory_rejects_empty_relative_base_and_files() {
    let temp = tempdir().unwrap();
    let file = temp.path().join("plain.txt");
    fs::write(&file, b"hello").unwrap();

    assert!(matches!(
        normalize_directory(Path::new(""), temp.path()),
        Err(ProjectWorkspaceError::EmptyPath)
    ));
    assert!(matches!(
        normalize_directory(Path::new("."), Path::new("relative/base")),
        Err(ProjectWorkspaceError::RelativeBase)
    ));
    assert!(matches!(
        normalize_directory(&file, temp.path()),
        Err(ProjectWorkspaceError::NotDirectory)
    ));
    const {
        assert!(PROJECT_WORKSPACE_SCHEMA_VERSION == 1);
        assert!(MAX_PROJECT_TABS >= 16);
        assert!(MAX_PROJECT_PATH_BYTES >= 1024);
        assert!(MAX_PROJECT_SUBTABS >= 8);
    }
}

#[test]
fn owner_pool_open_select_close_and_subtab_commit() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let other = root.join("second-project");
    fs::create_dir(&other).unwrap();

    let session = SessionStore::open_in_workspace(root.join("main.jsonl"), &root).unwrap();
    let owner = Agent::with_echo(session);
    let mut pool = ProjectOwnerPool::new(Arc::new(Mutex::new(owner))).unwrap();
    assert!(!pool.restore_checkpoint().unwrap());
    let first_id = pool.active_context().project_id.clone();

    let before = pool.subtab_state(&first_id).unwrap();
    let renamed = before.rename(&before.active_id, "work").unwrap();
    pool.commit_subtabs(&first_id, before.revision, renamed)
        .unwrap();
    let after: SubtabState = pool.subtab_state(&first_id).unwrap();
    assert_eq!(after.revision, before.revision + 1);
    assert_eq!(after.tabs[0].name, "work");

    let second_id = match pool.open(Some(&other)).unwrap() {
        OpenOutcome::Opened(id) => id,
        other => panic!("expected Opened, got {other:?}"),
    };
    assert_eq!(pool.active_context().project_id, second_id.as_str());
    pool.select(&first_id).unwrap();
    assert_eq!(pool.active_context().project_id, first_id);
    pool.close(second_id.as_str()).unwrap();
    assert_eq!(pool.workspace().tabs().len(), 1);
}
