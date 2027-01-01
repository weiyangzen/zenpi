#![cfg(all(test, feature = "remote"))]

use super::checkpoint::REMOTE_STATE_FILE;
use super::*;
use crate::remote::protocol::{Channel, Envelope, Message, Operation};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
fn fixture(
    root: &Path,
) -> (
    ProjectOwnerPool,
    Envelope,
    crate::worktree::subtab::SubtabState,
    String,
) {
    let owner = crate::core::Agent::with_echo(
        crate::session::SessionStore::open_in_workspace(root.join("quota.jsonl"), root).unwrap(),
    );
    let mut pool = ProjectOwnerPool::new(Arc::new(Mutex::new(owner))).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let before = pool.subtab_state(&project).unwrap();
    pool.commit_subtabs(
        &project,
        before.revision,
        before.rename(&before.active_id, "persisted").unwrap(),
    )
    .unwrap();
    let before = pool.subtab_state(&project).unwrap();
    let candidate = before.set_concurrency(&before.active_id, 3).unwrap();
    let mut request = Envelope::new(
        Channel::Control,
        Message::Request {
            operation: Operation::SetConcurrency,
            arguments: serde_json::json!({"subtab_id":before.active_id,"subtab_revision":before.revision,"concurrency":3}),
        },
    );
    request.id = Some("quota-intent".into());
    request.project_id = Some(project);
    request.session_id = Some(pool.active_context().session_id.clone());
    request.required_owner = Some(pool.workspace_owner().into());
    request.expected_revision = Some(pool.workspace_revision());
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&request).unwrap())
    );
    (pool, request, candidate, digest)
}
#[test]
fn unresolved_quota_serializes_new_identities_across_restart_until_explicit_repair() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, mut request, candidate, _) = fixture(&root);
    let other_root = root.join("other-project");
    std::fs::create_dir(&other_root).unwrap();
    let OpenOutcome::Opened(other_project) = pool.open(Some(&other_root)).unwrap() else {
        panic!("expected a separate project");
    };
    request.expected_revision = Some(pool.workspace_revision());
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&request).unwrap())
    );
    let device = "a".repeat(64);
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    let mut competing = request.clone();
    competing.id = Some("second-device-quota".into());
    let other = pool.subtab_state(other_project.as_str()).unwrap();
    let mut cross_project = competing.clone();
    cross_project.project_id = Some(other_project.as_str().into());
    cross_project.session_id = Some(
        pool.context(other_project.as_str())
            .unwrap()
            .session_id
            .clone(),
    );
    if let Message::Request { arguments, .. } = &mut cross_project.payload {
        arguments["subtab_id"] = serde_json::json!(other.active_id);
        arguments["subtab_revision"] = serde_json::json!(other.revision);
    }
    let cross_digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&cross_project).unwrap())
    );
    let cross_candidate = other.set_concurrency(&other.active_id, 3).unwrap();
    let competing_digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&competing).unwrap())
    );
    let owner = pool.owner(request.project_id.as_deref().unwrap()).unwrap();
    let checkpoint = std::fs::read(root.join("project-workspace.json")).unwrap();
    for restart in [false, true] {
        if restart {
            drop(pool);
            pool = ProjectOwnerPool::new(owner.clone()).unwrap();
            pool.restore_checkpoint().unwrap();
        }
        assert!(pool.quota_intent_pending());
        assert!(
            pool.reserve_remote_quota(
                &"b".repeat(64),
                &cross_project,
                &cross_digest,
                &cross_candidate
            )
            .is_err()
        );
        assert!(
            pool.reserve_remote_quota(&"b".repeat(64), &competing, &competing_digest, &candidate)
                .is_err()
        );
        assert_eq!(pool.unresolved_quota_intents().len(), 1);
        assert_eq!(
            std::fs::read(root.join("project-workspace.json")).unwrap(),
            checkpoint
        );
        assert_eq!(
            pool.workspace_receipt(&device, "quota-intent", &digest)
                .unwrap(),
            Some(serde_json::Value::Null)
        );
    }
    pool.reconcile_quota_intent(&device, "quota-intent")
        .unwrap();
    assert!(!pool.quota_intent_pending());
    let before = pool
        .subtab_state(request.project_id.as_deref().unwrap())
        .unwrap();
    competing.expected_revision = Some(pool.workspace_revision());
    competing.required_owner = Some(pool.workspace_owner().into());
    if let Message::Request { arguments, .. } = &mut competing.payload {
        arguments["subtab_revision"] = serde_json::json!(before.revision);
        arguments["concurrency"] = serde_json::json!(2);
    }
    let candidate = before.set_concurrency(&before.active_id, 2).unwrap();
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&competing).unwrap())
    );
    pool.reserve_remote_quota(&"b".repeat(64), &competing, &digest, &candidate)
        .unwrap();
    assert!(pool.quota_intent_pending());
}
#[test]
fn reservation_is_unknown_durable_and_only_local_idle_reconciliation_commits_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let revision = pool.workspace_revision();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    assert!(
        pool.commit_remote_subtabs(
            project,
            before.rename(&before.active_id, "wrong-candidate").unwrap(),
            &device,
            "quota-intent",
            &digest
        )
        .is_err()
    );
    assert_eq!(pool.subtab_state(project).unwrap(), before);
    assert_eq!(pool.workspace_revision(), revision);
    assert_eq!(
        pool.workspace_receipt(&device, "quota-intent", &digest)
            .unwrap(),
        Some(serde_json::Value::Null)
    );
    assert!(
        pool.reserve_remote_quota(&device, &request, &digest, &candidate)
            .is_err()
    );
    assert_eq!(pool.unresolved_quota_intents().len(), 1);
    assert!(pool.unresolved_worktree_intents().is_empty());
    let owner = pool.owner(project).unwrap();
    drop(pool);
    let mut pool = ProjectOwnerPool::new(owner.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    assert_eq!(pool.unresolved_quota_intents()[0]["concurrency"], 3);
    let lock = owner.lock().unwrap();
    assert!(
        pool.reconcile_quota_intent(&device, "quota-intent")
            .is_err()
    );
    drop(lock);
    let runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        crate::runtime::RuntimeConfig::default(),
        |_, _: (), _| Ok::<_, String>(()),
    )
    .unwrap();
    assert!(
        pool.reconcile_quota_intent(&device, "quota-intent")
            .is_err()
    );
    let mut other = ProjectOwnerPool::new(owner.clone()).unwrap();
    other.restore_checkpoint().unwrap();
    assert!(other.worker_handles(project).is_empty());
    assert!(
        other
            .reconcile_quota_intent(&device, "quota-intent")
            .is_err(),
        "foreign runtime lease must fence local repair"
    );
    drop(other);
    runner.shutdown_and_join().unwrap();
    let result = pool
        .reconcile_quota_intent(&device, "quota-intent")
        .unwrap();
    assert_eq!(pool.subtab_state(project).unwrap(), candidate);
    assert!(pool.unresolved_quota_intents().is_empty());
    assert_eq!(result["required_owner"], request.required_owner.unwrap());
    assert_eq!(pool.workspace_revision(), revision + 1);
    assert_eq!(
        pool.reconcile_quota_intent(&device, "quota-intent")
            .unwrap(),
        result
    );
    assert!(owner.lock().unwrap().session().turns().is_empty());
}
#[test]
fn failed_reservation_and_stale_intent_cannot_change_quota_or_overwrite_newer_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let path = root.join("project-workspace.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, [saved.as_slice(), b"\n"].concat()).unwrap();
    assert!(
        pool.reserve_remote_quota(&device, &request, &digest, &candidate)
            .is_err()
    );
    assert!(pool.unresolved_quota_intents().is_empty());
    assert_eq!(pool.subtab_state(project).unwrap(), before);
    std::fs::write(&path, &saved).unwrap();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    pool.commit_subtabs(
        project,
        before.revision,
        before.rename(&before.active_id, "newer").unwrap(),
    )
    .unwrap();
    let saved = std::fs::read(&path).unwrap();
    assert!(
        pool.reconcile_quota_intent(&device, "quota-intent")
            .is_err()
    );
    assert_eq!(std::fs::read(path).unwrap(), saved);
    assert_eq!(pool.unresolved_quota_intents().len(), 1);
}
#[test]
fn remote_state_stays_out_of_the_project_checkpoint_and_legacy_state_moves_out() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    let core = root.join("project-workspace.json");
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&core).unwrap()).unwrap();
    let keys: Vec<_> = saved.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            "schema_version",
            "sessions",
            "subtabs",
            "workspace",
            "workspace_revision"
        ]
    );
    let remote: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join(REMOTE_STATE_FILE)).unwrap()).unwrap();
    assert_eq!(remote["receipts"][0]["request_id"], "quota-intent");
    let owner = pool.active();
    drop(pool);
    // A pre-split checkpoint carries the same state inline; restoring it
    // moves the state out before the inline copy is dropped.
    let mut legacy = saved.clone();
    let revision = legacy
        .as_object_mut()
        .unwrap()
        .remove("workspace_revision")
        .unwrap();
    let mut inline = remote.clone();
    inline["revision"] = revision;
    legacy["remote_workspace"] = inline;
    std::fs::write(&core, serde_json::to_vec(&legacy).unwrap()).unwrap();
    std::fs::remove_file(root.join(REMOTE_STATE_FILE)).unwrap();
    let mut restored = ProjectOwnerPool::new(owner).unwrap();
    assert!(restored.restore_checkpoint().unwrap());
    assert_eq!(restored.unresolved_quota_intents().len(), 1);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&core).unwrap()).unwrap(),
        saved
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(root.join(REMOTE_STATE_FILE)).unwrap()
        )
        .unwrap(),
        remote
    );
}
#[test]
fn checkpoint_refuses_corrupt_quota_intents_without_starting_workers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    let owner = pool.active();
    let path = root.join(REMOTE_STATE_FILE);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    drop(pool);
    for field in ["candidate", "request", "before", "unknown"] {
        let mut corrupt = saved.clone();
        let intent = &mut corrupt["receipts"][0]["quota_intent"];
        match field {
            "candidate" => intent["candidate"]["tabs"][0]["concurrency"] = serde_json::json!(4),
            "request" => {
                intent["request"]["payload"]["arguments"]["concurrency"] = serde_json::json!("3")
            }
            "before" => intent["before"]["revision"] = serde_json::json!(999),
            _ => intent["unknown"] = serde_json::json!(true),
        }
        std::fs::write(&path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        let mut restored = ProjectOwnerPool::new(owner.clone()).unwrap();
        assert!(restored.restore_checkpoint().is_err(), "{field}");
        assert!(
            restored
                .worker_handles(request.project_id.as_deref().unwrap())
                .is_empty()
        );
    }
    assert!(!root.join(".zenpi/workers").exists());
}
#[test]
fn reserved_growth_claims_new_writers_before_raising_a_live_scheduler() {
    use crate::runtime::{JobOutcome, RuntimeConfig, RuntimeEvent};
    use std::{sync::mpsc, time::Duration};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let (entered, starts) = mpsc::channel();
    let released = Arc::new((Mutex::new(vec![false; 4]), std::sync::Condvar::new()));
    let gates = released.clone();
    let mut runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        RuntimeConfig::default(),
        move |worker, index: usize, token| {
            let mut agent = worker.agent().lock().unwrap();
            entered
                .send((index, agent.session().session_id().to_owned()))
                .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut ready = gates.0.lock().unwrap();
            while !ready[index] && !token.is_cancelled() {
                assert!(std::time::Instant::now() < deadline);
                ready = gates
                    .1
                    .wait_timeout(ready, Duration::from_millis(5))
                    .unwrap()
                    .0;
            }
            drop(ready);
            agent
                .process_with_cancel(
                    crate::core::TurnInputRequest::new(format!("growth-job-{index}")),
                    || token.is_cancelled(),
                )
                .map(|_| index)
                .map_err(|error| error.to_string())
        },
    )
    .unwrap();
    let ids: Vec<_> = (0..4)
        .map(|index| runner.try_submit(index).unwrap())
        .collect();
    let first = starts.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(first.0, 0);
    while !matches!(runner.recv_timeout(Duration::from_secs(3)).unwrap(), RuntimeEvent::Queued { id, depth: 3 } if id == ids[3])
    {
    }
    assert!(
        runner
            .grow_reserved(&mut pool, &device, "quota-intent", &digest)
            .is_err()
    );
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    let checkpoint = std::fs::read(root.join("project-workspace.json")).unwrap();
    assert!(
        runner
            .grow_reserved(&mut pool, "foreign", "quota-intent", &digest)
            .is_err()
    );
    assert!(
        runner
            .grow_reserved(&mut pool, &device, "quota-intent", &"0".repeat(64))
            .is_err()
    );
    runner
        .grow_reserved(&mut pool, &device, "quota-intent", &digest)
        .unwrap();
    assert_eq!(runner.quota(), 3);
    assert_eq!(runner.applied_concurrency(), 1);
    assert_eq!(pool.worker_handles(project).len(), 3);
    assert!(
        starts.recv_timeout(Duration::from_millis(30)).is_err(),
        "preparing ownership must not apply scheduler quota"
    );
    assert!(
        runner
            .grow_reserved(&mut pool, &device, "quota-intent", &digest)
            .is_err()
    );
    assert!(
        pool.reconcile_quota_intent(&device, "quota-intent")
            .is_err()
    );
    runner
        .try_set_concurrency(3)
        .unwrap()
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    assert_eq!(runner.applied_concurrency(), 3);
    let added: Vec<_> = (0..2)
        .map(|_| starts.recv_timeout(Duration::from_secs(3)).unwrap())
        .collect();
    assert_eq!(
        added
            .iter()
            .map(|(index, _)| *index)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([1, 2])
    );
    let sessions: BTreeSet<_> = std::iter::once(first.1)
        .chain(added.into_iter().map(|(_, session)| session))
        .collect();
    assert_eq!(sessions.len(), 3);
    assert!(
        starts.recv_timeout(Duration::from_millis(30)).is_err(),
        "fourth task must remain queued at quota three"
    );
    assert_eq!(
        std::fs::read(root.join("project-workspace.json")).unwrap(),
        checkpoint
    );
    assert_eq!(
        pool.subtab_state(project).unwrap(),
        before,
        "runtime application is not a configuration commit"
    );
    released.0.lock().unwrap().fill(true);
    released.1.notify_all();
    let mut done = BTreeSet::new();
    while done.len() < 4 {
        if let RuntimeEvent::Completed { id, outcome } =
            runner.recv_timeout(Duration::from_secs(3)).unwrap()
        {
            assert!(matches!(outcome, JobOutcome::Succeeded(_)));
            assert!(done.insert(id.get()));
        }
    }
    assert!(sessions.contains(&starts.recv_timeout(Duration::from_secs(3)).unwrap().1));
    runner.shutdown_and_join().unwrap();
    pool.reconcile_quota_intent(&device, "quota-intent")
        .unwrap();
    assert_eq!(pool.subtab_state(project).unwrap(), candidate);
    assert!(
        pool.owner(project)
            .unwrap()
            .lock()
            .unwrap()
            .session()
            .turns()
            .is_empty()
    );
    pool.retire_worker_owners(project).unwrap();
}

#[test]
fn failed_growth_rolls_back_staged_claims_and_preserves_original_live_capacity() {
    use crate::runtime::{RuntimeConfig, RuntimeEvent};
    use std::time::Duration;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let mut runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        RuntimeConfig::default(),
        |_, index: usize, _| Ok::<_, String>(index),
    )
    .unwrap();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    let key = crate::worktree::worker::key(
        project,
        pool.active_context().session_id.as_str(),
        &before.active_id,
        2,
    )
    .unwrap();
    let master = pool.owner(project).unwrap();
    let guard = master.lock().unwrap();
    assert!(
        runner
            .grow_reserved(&mut pool, &device, "quota-intent", &digest)
            .is_err()
    );
    assert_eq!(pool.worker_handles(project).len(), 1);
    drop(guard);
    #[cfg(unix)]
    let alias = root.join(format!(".zenpi/workers/{key}.lease"));
    #[cfg(unix)]
    {
        let outside = root.join("outside-lease");
        std::fs::write(&outside, b"preserve").unwrap();
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        assert!(
            runner
                .grow_reserved(&mut pool, &device, "quota-intent", &digest)
                .is_err()
        );
        assert_eq!(runner.quota(), 1);
        assert_eq!(runner.applied_concurrency(), 1);
        assert_eq!(
            pool.worker_handles(project).len(),
            1,
            "partial growth must not publish owners"
        );
        assert_eq!(std::fs::read(&outside).unwrap(), b"preserve");
    }
    runner.try_submit(7).unwrap();
    loop {
        if let RuntimeEvent::Completed { outcome, .. } =
            runner.recv_timeout(Duration::from_secs(3)).unwrap()
        {
            assert!(matches!(outcome, crate::runtime::JobOutcome::Succeeded(7)));
            break;
        }
    }
    #[cfg(unix)]
    std::fs::remove_file(alias).unwrap();
    runner
        .grow_reserved(&mut pool, &device, "quota-intent", &digest)
        .unwrap();
    assert_eq!(runner.quota(), 3);
    assert_eq!(runner.applied_concurrency(), 1);
    runner
        .try_set_concurrency(3)
        .unwrap()
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    runner.shutdown_and_join().unwrap();
    pool.reconcile_quota_intent(&device, "quota-intent")
        .unwrap();
    pool.retire_worker_owners(project).unwrap();
}

#[test]
fn stale_growth_intent_cannot_prepare_new_owners_or_advance_runner_scope() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    pool.commit_subtabs(
        project,
        before.revision,
        before.rename(&before.active_id, "newer").unwrap(),
    )
    .unwrap();
    let mut runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        crate::runtime::RuntimeConfig::default(),
        |_, _: (), _| Ok::<_, String>(()),
    )
    .unwrap();
    let revision = runner.scope().3;
    let saved = std::fs::read(root.join("project-workspace.json")).unwrap();
    assert!(
        runner
            .grow_reserved(&mut pool, &device, "quota-intent", &digest)
            .is_err()
    );
    assert_eq!(runner.quota(), 1);
    assert_eq!(runner.applied_concurrency(), 1);
    assert_eq!(runner.scope().3, revision);
    assert_eq!(pool.worker_handles(project).len(), 1);
    assert_eq!(
        std::fs::read(root.join("project-workspace.json")).unwrap(),
        saved
    );
    runner.shutdown_and_join().unwrap();
    pool.retire_worker_owners(project).unwrap();
}

#[test]
fn newly_grown_detached_writer_keeps_all_claims_until_actual_exit() {
    use crate::runtime::{RuntimeConfig, RuntimeEvent};
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let owner = pool.owner(project).unwrap();
    let (entered, starts) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let (finished, ends) = mpsc::channel();
    let mut runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        RuntimeConfig::default(),
        move |worker, index: usize, _| {
            let _guard = worker.agent().lock().unwrap();
            entered.send(index).unwrap();
            if index == 1 {
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                finished.send(()).unwrap();
            }
            Ok::<_, String>(index)
        },
    )
    .unwrap();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    runner
        .grow_reserved(&mut pool, &device, "quota-intent", &digest)
        .unwrap();
    runner
        .try_set_concurrency(3)
        .unwrap()
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    runner.try_submit(1).unwrap();
    assert_eq!(starts.recv_timeout(Duration::from_secs(3)).unwrap(), 1);
    // Complete a different slot without freeing the detached writer's claims.
    runner.try_submit(0).unwrap();
    assert_eq!(starts.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
    loop {
        if matches!(
            runner.recv_timeout(Duration::from_secs(3)).unwrap(),
            RuntimeEvent::Completed {
                outcome: crate::runtime::JobOutcome::Succeeded(0),
                ..
            }
        ) {
            break;
        }
    }
    runner
        .shutdown_and_join_with_events(Duration::from_millis(20), |_| {})
        .unwrap();
    assert!(pool.retire_worker_owners(project).is_err());
    drop(pool);
    let mut restored = ProjectOwnerPool::new(owner).unwrap();
    restored.restore_checkpoint().unwrap();
    assert!(
        restored
            .reconcile_quota_intent(&device, "quota-intent")
            .is_err(),
        "restart must not ignore detached new-slot leases"
    );
    release.send(()).unwrap();
    ends.recv_timeout(Duration::from_secs(3)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while restored
        .reconcile_quota_intent(&device, "quota-intent")
        .is_err()
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(restored.subtab_state(project).unwrap(), candidate);
    assert!(restored.worker_handles(project).is_empty());
}

#[test]
fn post_reservation_commit_failure_remains_unknown_until_explicit_repair() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    let path = root.join("project-workspace.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, [saved.as_slice(), b"\n"].concat()).unwrap();
    assert!(
        pool.commit_remote_subtabs(project, candidate, &device, "quota-intent", &digest)
            .is_err()
    );
    assert_eq!(pool.subtab_state(project).unwrap(), before);
    assert_eq!(
        pool.workspace_receipt(&device, "quota-intent", &digest)
            .unwrap(),
        Some(serde_json::Value::Null)
    );
    let owner = pool.active();
    drop(pool);
    let mut restored = ProjectOwnerPool::new(owner).unwrap();
    restored.restore_checkpoint().unwrap();
    assert_eq!(restored.unresolved_quota_intents().len(), 1);
    assert_eq!(
        restored
            .workspace_receipt(&device, "quota-intent", &digest)
            .unwrap(),
        Some(serde_json::Value::Null)
    );
    assert!(restored.worker_handles(project).is_empty());
    restored
        .reconcile_quota_intent(&device, "quota-intent")
        .unwrap();
    assert_eq!(
        restored.subtab_state(project).unwrap().tabs[0].concurrency,
        3
    );
}

#[test]
fn reserved_runtime_settlement_commits_only_after_ack_and_supports_lower_then_grow_again() {
    use crate::runtime::{RuntimeConfig, RuntimeEvent};
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let (started, starts) = mpsc::channel();
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gates = release.clone();
    let mut runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        RuntimeConfig {
            event_capacity: 1,
            ..RuntimeConfig::default()
        },
        move |worker, index: usize, token| {
            let mut agent = worker.agent().lock().unwrap();
            started.send(index).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !gates.load(std::sync::atomic::Ordering::Acquire) && !token.is_cancelled() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            agent
                .process_with_cancel(
                    crate::core::TurnInputRequest::new(format!("settled-{index}")),
                    || token.is_cancelled(),
                )
                .map(|_| index)
                .map_err(|error| error.to_string())
        },
    )
    .unwrap();
    runner.try_submit(0).unwrap();
    starts.recv_timeout(Duration::from_secs(3)).unwrap();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    runner
        .begin_reserved_quota(&mut pool, &device, "quota-intent", &digest)
        .unwrap();
    assert!(runner.quota_change_pending());
    assert_eq!(runner.configured_quota(), 1);
    assert_eq!(runner.quota(), 3);
    std::thread::sleep(Duration::from_millis(30));
    assert!(runner.poll_reserved_quota(&mut pool).unwrap().is_none());
    assert_eq!(pool.subtab_state(project).unwrap(), before);
    assert_eq!(runner.applied_concurrency(), 1);
    assert_eq!(
        runner.try_submit(1).unwrap_err(),
        crate::runtime::SubmitError::QueueFull
    );
    assert!(
        runner
            .begin_reserved_quota(&mut pool, &device, "quota-intent", &digest)
            .is_err()
    );
    assert!(runner.try_set_concurrency(2).is_err());
    assert!(matches!(
        runner.recv_timeout(Duration::from_secs(3)).unwrap(),
        RuntimeEvent::Accepted { .. }
    ));
    assert!(matches!(
        runner.recv_timeout(Duration::from_secs(3)).unwrap(),
        RuntimeEvent::Started { .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    let result = loop {
        if let Some(value) = runner.poll_reserved_quota(&mut pool).unwrap() {
            break value;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(!runner.quota_change_pending());
    assert_eq!(runner.configured_quota(), 3);
    assert_eq!(runner.scope().3, candidate.revision);
    assert_eq!(pool.subtab_state(project).unwrap(), candidate);
    assert_eq!(
        pool.workspace_receipt(&device, "quota-intent", &digest)
            .unwrap(),
        Some(result)
    );
    assert!(
        runner
            .begin_reserved_quota(&mut pool, &device, "quota-intent", &digest)
            .is_err(),
        "settled identity cannot apply twice"
    );
    // Lower while a real writer is held; retain all claims and capacity.
    let reserve = |pool: &mut ProjectOwnerPool, count: u16, id: &str| {
        let state = pool.subtab_state(project).unwrap();
        let mut req = request.clone();
        req.id = Some(id.into());
        req.expected_revision = Some(pool.workspace_revision());
        req.payload = Message::Request {
            operation: Operation::SetConcurrency,
            arguments: serde_json::json!({"subtab_id":state.active_id,"subtab_revision":state.revision,"concurrency":count}),
        };
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&req).unwrap()));
        pool.reserve_remote_quota(
            &device,
            &req,
            &hash,
            &state.set_concurrency(&state.active_id, count).unwrap(),
        )
        .unwrap();
        hash
    };
    for (id, count) in [("lower-live", 1), ("raise-live", 3), ("grow-again", 4)] {
        let hash = reserve(&mut pool, count, id);
        runner
            .begin_reserved_quota(&mut pool, &device, id, &hash)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while runner.poll_reserved_quota(&mut pool).unwrap().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(runner.configured_quota(), count);
        assert_eq!(runner.applied_concurrency(), count);
        assert_eq!(
            pool.subtab_state(project).unwrap().tabs[0].concurrency,
            count
        );
        assert_eq!(runner.quota(), if count == 4 { 4 } else { 3 });
    }
    assert!(pool.retire_worker_owners(project).is_err());
    runner.try_submit(1).unwrap();
    assert_eq!(starts.recv_timeout(Duration::from_secs(3)).unwrap(), 1);
    release.store(true, std::sync::atomic::Ordering::Release);
    let mut completed = 0;
    while completed < 2 {
        if let RuntimeEvent::Completed { outcome, .. } =
            runner.recv_timeout(Duration::from_secs(3)).unwrap()
        {
            assert!(matches!(outcome, crate::runtime::JobOutcome::Succeeded(_)));
            completed += 1;
        }
    }
    runner.shutdown_and_join().unwrap();
    pool.retire_worker_owners(project).unwrap();
}

#[test]
fn applied_runtime_checkpoint_conflict_keeps_unknown_receipt_and_submission_fence() {
    use crate::runtime::RuntimeConfig;
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let mut runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        RuntimeConfig::default(),
        |_, _: (), _| Ok::<_, String>(()),
    )
    .unwrap();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    runner
        .begin_reserved_quota(&mut pool, &device, "quota-intent", &digest)
        .unwrap();
    let path = root.join("project-workspace.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, [saved.as_slice(), b"\n"].concat()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while runner.applied_concurrency() != 3 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(runner.poll_reserved_quota(&mut pool).is_err());
    assert_eq!(runner.scope().3, before.revision);
    assert_eq!(runner.configured_quota(), 1);
    assert!(runner.quota_change_pending());
    assert!(runner.try_submit(()).is_err());
    assert!(
        runner.try_set_concurrency(1).is_err(),
        "unresolved application cannot be overwritten by a second runtime change"
    );
    assert_eq!(pool.subtab_state(project).unwrap(), before);
    assert_eq!(
        pool.workspace_receipt(&device, "quota-intent", &digest)
            .unwrap(),
        Some(serde_json::Value::Null)
    );
    runner.shutdown_and_join().unwrap();
    pool.retire_worker_owners(project).unwrap();
    let owner = pool.active();
    drop(pool);
    let mut restored = ProjectOwnerPool::new(owner).unwrap();
    restored.restore_checkpoint().unwrap();
    assert_eq!(restored.subtab_state(project).unwrap(), before);
    assert_eq!(restored.unresolved_quota_intents().len(), 1);
    restored
        .reconcile_quota_intent(&device, "quota-intent")
        .unwrap();
    assert_eq!(restored.subtab_state(project).unwrap(), candidate);
}

#[test]
fn shutdown_does_not_settle_an_unapplied_reserved_quota_command() {
    use crate::runtime::RuntimeConfig;
    use std::{sync::mpsc, time::Duration};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let (started, starts) = mpsc::channel();
    let mut runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        RuntimeConfig {
            event_capacity: 1,
            ..RuntimeConfig::default()
        },
        move |_, _: (), token| {
            started.send(()).unwrap();
            while !token.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok::<_, String>(())
        },
    )
    .unwrap();
    runner.try_submit(()).unwrap();
    starts.recv_timeout(Duration::from_secs(3)).unwrap();
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    runner
        .try_shutdown_with_grace(Duration::from_secs(1))
        .unwrap();
    runner
        .begin_reserved_quota(&mut pool, &device, "quota-intent", &digest)
        .unwrap();
    assert!(runner.poll_reserved_quota(&mut pool).unwrap().is_none());
    runner.shutdown_and_join().unwrap();
    assert_eq!(pool.subtab_state(project).unwrap(), before);
    assert_eq!(
        pool.workspace_receipt(&device, "quota-intent", &digest)
            .unwrap(),
        Some(serde_json::Value::Null)
    );
    pool.retire_worker_owners(project).unwrap();
}

#[test]
fn scope_refresh_refuses_changed_execution_quota_session_regression_and_pending_intent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut pool, request, candidate, digest) = fixture(&root);
    let device = "a".repeat(64);
    let project = request.project_id.as_deref().unwrap();
    let before = pool.subtab_state(project).unwrap();
    let mut runner = crate::worktree::worktree_runner::WorktreeRunner::spawn(
        &mut pool,
        project,
        &before.active_id,
        crate::runtime::RuntimeConfig::default(),
        |_, _: (), _| Ok::<_, String>(()),
    )
    .unwrap();
    let captured = runner.scope().3;
    for change in ["quota", "root", "kind", "regression", "removed"] {
        let mut changed = before.clone();
        changed.revision += 1;
        match change {
            "quota" => changed.tabs[0].concurrency = 2,
            "root" => changed.tabs[0].root = root.join("different"),
            "kind" => changed.tabs[0].kind = crate::worktree::subtab::SubtabKind::InPlace,
            "regression" => changed.revision = captured - 1,
            _ => changed.tabs.clear(),
        }
        pool.subtabs.insert(project.into(), changed);
        assert!(runner.refresh_unchanged_scope(&pool).is_err(), "{change}");
        assert_eq!(runner.scope().3, captured);
    }
    pool.subtabs.insert(project.into(), before.clone());
    let session = pool.contexts.get(project).unwrap().session_id.clone();
    pool.contexts.get_mut(project).unwrap().session_id = "different-session".into();
    assert!(runner.refresh_unchanged_scope(&pool).is_err());
    pool.contexts.get_mut(project).unwrap().session_id = session;
    pool.reserve_remote_quota(&device, &request, &digest, &candidate)
        .unwrap();
    runner
        .begin_reserved_quota(&mut pool, &device, "quota-intent", &digest)
        .unwrap();
    assert!(runner.refresh_unchanged_scope(&pool).is_err());
    assert_eq!(runner.scope().3, captured);
    runner.shutdown_and_join().unwrap();
    pool.retire_worker_owners(project).unwrap();
}
