#![cfg(test)]

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::test_helpers::{phone, request};
use super::{Lane, Runner, WorktreeHost};
use crate::remote::{
    auth::DeviceRegistry,
    host_adapter::HostAdapter,
    protocol::{ErrorCode, Message, Operation},
};
use crate::worktree::{worker_progress::WorkerProgress, worktree_runner::WorkerPrompt};
use crate::{
    core::{Agent, AgentError},
    project_workspace::ProjectOwnerPool,
    runtime::RuntimeConfig,
    session::SessionStore,
};

#[test]
fn worker_output_pages_remain_device_scoped_readonly_after_retirement_and_restart() {
    use crate::remote::protocol::ExecutionState;
    use sha2::Digest;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let state = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let foreign = phone(&registry, &project);
    let raw = format!(
        "API_KEY=PRIVATE_PAGED_WORKER\n{}",
        "\u{4e2d} answer\n".repeat(1800)
    );
    let prompt = request(
        &pool,
        "paged-worker",
        Operation::Prompt,
        json!({"text":raw,"subtab_id":state.active_id,"subtab_revision":state.revision}),
    );
    let mut controller = WorktreeHost::default();
    assert_eq!(
        controller
            .dispatch_prompt(&mut pool, &registry, &device, &prompt, false)
            .execution_state,
        Some(ExecutionState::Accepted)
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(pool.worker_handles(&project).is_empty());
    let another = request(
        &pool,
        "other-device-task",
        Operation::Prompt,
        json!({"text":"OTHER_DEVICE_HISTORY_ONLY","subtab_id":state.active_id,"subtab_revision":state.revision}),
    );
    assert_eq!(
        controller
            .dispatch_prompt(&mut pool, &registry, &foreign, &another, false)
            .execution_state,
        Some(ExecutionState::Accepted)
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let status = super::super::worker_progress::listing(&pool, device.id(), &project);
    assert_eq!(status[0]["state"], "succeeded");
    assert_eq!(status[0]["output_truncated"], true);
    assert!(
        status[0].get("output_turn_id").is_none(),
        "internal correlation is not a status field"
    );
    let mut read = request(
        &pool,
        "read-worker",
        Operation::TranscriptRead,
        json!({"request_id":"paged-worker","offset":0,"digest":null}),
    );
    read.required_owner = None;
    read.expected_revision = None;
    let mut history = read.clone();
    history.payload = Message::Request {
        operation: Operation::TranscriptRead,
        arguments: json!({"request_id":"paged-worker","view":"history","offset":0,"digest":null}),
    };
    let list = crate::remote::transcript::read(&pool, &registry, &device, &history).unwrap();
    assert_eq!(list["turns"].as_array().unwrap().len(), 2);
    assert_eq!(list["turns"][0]["role"], "user");
    assert_eq!(list["turns"][1]["role"], "assistant");
    assert!(!list.to_string().contains("PRIVATE_PAGED_WORKER"));
    assert!(!list.to_string().contains("OTHER_DEVICE_HISTORY_ONLY"));
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &foreign, &history),
        Err(ErrorCode::InvalidRequest)
    );
    let user_id = list["turns"][0]["id"].as_str().unwrap();
    let mut user_read = read.clone();
    user_read.payload = Message::Request {
        operation: Operation::TranscriptRead,
        arguments: json!({"request_id":"paged-worker","turn_id":user_id,"offset":0,"digest":null}),
    };
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &user_read).unwrap()["role"],
        "user"
    );
    if let Message::Request { arguments, .. } = &mut user_read.payload {
        arguments["turn_id"] = json!("foreign-turn");
    }
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &user_read),
        Err(ErrorCode::InvalidRequest)
    );
    let first = crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap();
    assert_eq!(first["request_id"], "paged-worker");
    assert_eq!(first["subtab_id"], state.active_id);
    assert!(first["has_more"].as_bool().unwrap());
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &foreign, &read),
        Err(ErrorCode::InvalidRequest)
    );
    let journal_path = std::fs::read_dir(root.join(".zenpi/workers"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|value| value == "jsonl"))
        .unwrap();
    let original = std::fs::read(&journal_path).unwrap();
    let records: Vec<Value> = original
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    for field in [
        "device_id",
        "request_id",
        "project_id",
        "session_id",
        "subtab_id",
        "worker_session_id",
        "worker_key",
        "worker_slot",
        "request_fingerprint",
        "output_digest",
        "type",
    ] {
        let mut changed = records.clone();
        let binding = changed
            .iter_mut()
            .find(|record| record["event"]["type"] == "remote_worker_output_v1")
            .unwrap();
        binding["event"][field] = json!("foreign-binding");
        let mut bytes = Vec::new();
        for record in changed {
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\n');
        }
        std::fs::write(&journal_path, bytes).unwrap();
        assert_eq!(
            crate::remote::transcript::read(&pool, &registry, &device, &read),
            Err(ErrorCode::InvalidRequest),
            "{field}"
        );
        std::fs::write(&journal_path, &original).unwrap();
    }
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap(),
        first
    );
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &history).unwrap(),
        list
    );
    let mut changed = records.clone();
    let output_id = first["turn_id"].as_str().unwrap();
    let output = changed
        .iter_mut()
        .find(|record| record["turn"]["id"] == output_id)
        .unwrap();
    output["turn"]["content"] = json!("unrelated replacement answer");
    let mut bytes = Vec::new();
    for record in changed {
        serde_json::to_writer(&mut bytes, &record).unwrap();
        bytes.push(b'\n');
    }
    std::fs::write(&journal_path, bytes).unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read),
        Err(ErrorCode::InvalidRequest)
    );
    let mut changed = records.clone();
    changed
        .iter_mut()
        .find(|record| record["turn"]["id"] == output_id)
        .unwrap()["turn"]["content"] = json!("unrelated replacement answer");
    changed
        .iter_mut()
        .find(|record| record["event"]["type"] == "remote_worker_output_v1")
        .unwrap()["event"]["output_digest"] = json!(format!(
        "{:x}",
        sha2::Sha256::digest(b"unrelated replacement answer")
    ));
    let mut bytes = Vec::new();
    for record in changed {
        serde_json::to_writer(&mut bytes, &record).unwrap();
        bytes.push(b'\n');
    }
    std::fs::write(&journal_path, bytes).unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read),
        Err(ErrorCode::InvalidRequest)
    );
    std::fs::write(&journal_path, &original).unwrap();
    {
        let mut journal = SessionStore::open_existing_writable(&journal_path).unwrap();
        let binding = journal
            .events()
            .iter()
            .find(|event| event["type"] == "remote_worker_output_v1")
            .unwrap()
            .clone();
        journal.append_event(binding).unwrap();
    }
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read),
        Err(ErrorCode::InvalidRequest)
    );
    std::fs::write(&journal_path, &original).unwrap();
    let mut changed = records.clone();
    changed
        .iter_mut()
        .find(|record| record["turn"]["id"] == user_id)
        .unwrap()["turn"]["content"] = json!("REPLACED_INPUT_NOT_THIS_TASK");
    let mut bytes = Vec::new();
    for record in changed {
        serde_json::to_writer(&mut bytes, &record).unwrap();
        bytes.push(b'\n');
    }
    std::fs::write(&journal_path, bytes).unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &history),
        Err(ErrorCode::InvalidRequest)
    );
    std::fs::write(&journal_path, &original).unwrap();
    let mut changed = records.clone();
    let binding = changed
        .iter_mut()
        .find(|record| record["event"]["type"] == "remote_worker_output_v1")
        .unwrap();
    binding["event"]["history"][0]["digest"] = json!("0".repeat(64));
    let forged_digest = format!(
        "{:x}",
        sha2::Sha256::digest(serde_json::to_vec(&binding["event"]["history"]).unwrap())
    );
    binding["event"]["history_digest"] = json!(forged_digest);
    let mut bytes = Vec::new();
    for record in changed {
        serde_json::to_writer(&mut bytes, &record).unwrap();
        bytes.push(b'\n');
    }
    std::fs::write(&journal_path, bytes).unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &history),
        Err(ErrorCode::InvalidRequest)
    );
    std::fs::write(&journal_path, &original).unwrap();
    let before: BTreeMap<_, _> = std::fs::read_dir(root.join(".zenpi/workers"))
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    drop(pool);
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &history).unwrap(),
        list
    );
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap(),
        first
    );
    let master_before = std::fs::read(master.lock().unwrap().session().path()).unwrap();
    let checkpoint_before = std::fs::read(root.join("project-workspace.json")).unwrap();
    let routed = HostAdapter::dispatch_owned(&mut pool, &registry, &device, read.clone());
    assert!(matches!(routed.payload, Message::Response { result } if result == first));
    let mut joined = first["text"].as_str().unwrap().to_owned();
    let mut page = first;
    while page["has_more"] == true {
        read.payload = Message::Request {
            operation: Operation::TranscriptRead,
            arguments: json!({"request_id":"paged-worker","offset":page["next_offset"],"digest":page["digest"]}),
        };
        page = crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap();
        assert!(
            !page["text"]
                .as_str()
                .unwrap()
                .contains("PRIVATE_PAGED_WORKER")
        );
        joined.push_str(page["text"].as_str().unwrap());
    }
    assert_eq!(joined, crate::security::redact_text(&raw, &[]));
    if let Message::Request { arguments, .. } = &mut read.payload {
        arguments["digest"] = json!("0".repeat(64));
    }
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read),
        Err(ErrorCode::RevisionConflict)
    );
    for (path, bytes) in before {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    assert!(pool.worker_handles(&project).is_empty());
    assert_eq!(
        std::fs::read(master.lock().unwrap().session().path()).unwrap(),
        master_before
    );
    assert_eq!(
        std::fs::read(root.join("project-workspace.json")).unwrap(),
        checkpoint_before
    );
    registry.revoke(device.id()).unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read),
        Err(ErrorCode::Unauthorized)
    );
    assert!(master.lock().unwrap().session().turns().is_empty());
}

#[test]
fn live_growth_at_global_capacity_refuses_before_reservation_then_fits_after_retirement() {
    use crate::remote::protocol::ExecutionState;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let other_root = root.join("other-project");
    std::fs::create_dir(&other_root).unwrap();
    let crate::project_workspace::OpenOutcome::Opened(other_project) =
        pool.open(Some(&other_root)).unwrap()
    else {
        panic!("expected another project");
    };
    let other = pool.subtab_state(other_project.as_str()).unwrap();
    pool.commit_subtabs(
        other_project.as_str(),
        other.revision,
        other.set_concurrency(&other.active_id, 63).unwrap(),
    )
    .unwrap();
    for slot in 0..63 {
        pool.worker_owner(other_project.as_str(), &other.active_id, slot)
            .unwrap();
    }
    pool.select(&project).unwrap();
    let state = pool.subtab_state(&project).unwrap();
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &state.active_id,
        RuntimeConfig::default(),
        |worker, job: WorkerPrompt, token| {
            worker
                .agent()
                .lock()
                .unwrap()
                .process_with_cancel(crate::core::TurnInputRequest::new(job.text), || {
                    token.is_cancelled()
                })
        },
    )
    .unwrap();
    let mut controller = WorktreeHost::default();
    let key = (project.clone(), state.active_id.clone());
    controller.lanes.insert(
        key.clone(),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live: Arc::new(crate::remote::live_text::LivePromptText::default()),
        },
    );
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let quota = request(
        &pool,
        "global-capacity-growth",
        Operation::SetConcurrency,
        json!({"subtab_id":state.active_id,"subtab_revision":state.revision,"concurrency":2}),
    );
    let checkpoint = std::fs::read(root.join("project-workspace.json")).unwrap();
    let journals = std::fs::read_dir(root.join(".zenpi/workers"))
        .unwrap()
        .count();
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap()
            .code,
        Some(ErrorCode::ResourceLimit)
    );
    assert!(!pool.quota_intent_pending());
    assert_eq!(pool.worker_handles(&project).len(), 1);
    assert_eq!(pool.worker_handles(other_project.as_str()).len(), 63);
    assert_eq!(
        std::fs::read(root.join("project-workspace.json")).unwrap(),
        checkpoint
    );
    assert_eq!(
        std::fs::read_dir(root.join(".zenpi/workers"))
            .unwrap()
            .count(),
        journals
    );
    assert_eq!(controller.lanes[&key].runner.applied_concurrency(), 1);
    assert!(!controller.lanes[&key].runner.quota_change_pending());
    pool.retire_worker_owners(other_project.as_str()).unwrap();
    for slot in 0..62 {
        pool.worker_owner(other_project.as_str(), &other.active_id, slot)
            .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let result = controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap();
        if result.execution_state == Some(ExecutionState::Succeeded) {
            break;
        }
        assert_eq!(result.execution_state, Some(ExecutionState::UnknownOutcome));
        assert!(Instant::now() < deadline, "{result:?}");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(controller.lanes[&key].runner.quota(), 2);
    assert_eq!(pool.worker_handles(other_project.as_str()).len(), 62);
    assert_eq!(pool.worker_handles(&project).len(), 2);
    assert_eq!(controller.lanes[&key].runner.applied_concurrency(), 2);
    assert_eq!(pool.subtab_state(&project).unwrap().tabs[0].concurrency, 2);
    assert!(!pool.quota_intent_pending());
    controller.shutdown(&pool, Instant::now() + Duration::from_secs(1));
    pool.retire_worker_owners(&project).unwrap();
    pool.retire_worker_owners(other_project.as_str()).unwrap();
    assert!(master.lock().unwrap().session().turns().is_empty());
}

#[test]
fn remote_live_quota_retries_settle_once_and_new_prompts_use_committed_scope() {
    use crate::remote::protocol::ExecutionState;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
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
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let revoked = phone(&registry, &project);
    let release = Arc::new(AtomicBool::new(false));
    let gates = release.clone();
    let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let starts = entered.clone();
    let live = Arc::new(crate::remote::live_text::LivePromptText::default());
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &before.active_id,
        RuntimeConfig {
            event_capacity: 1,
            ..RuntimeConfig::default()
        },
        move |worker, job: WorkerPrompt, token| {
            let mut agent = worker.agent().lock().unwrap();
            starts.fetch_add(1, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !gates.load(Ordering::Acquire) && !token.is_cancelled() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            agent.process_with_cancel(crate::core::TurnInputRequest::new(job.text), || {
                token.is_cancelled()
            })
        },
    )
    .unwrap();
    let mut controller = WorktreeHost::default();
    let key = (project.clone(), before.active_id.clone());
    controller.lanes.insert(
        key.clone(),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live,
        },
    );
    let prompt = request(
        &pool,
        "held",
        Operation::Prompt,
        json!({"text":"held-task", "subtab_id":before.active_id,"subtab_revision":before.revision}),
    );
    let accepted = controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false);
    assert_eq!(accepted.execution_state, Some(ExecutionState::Accepted));
    let deadline = Instant::now() + Duration::from_secs(3);
    while entered.load(Ordering::Acquire) < 1 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let quota = request(
        &pool,
        "live-quota",
        Operation::SetConcurrency,
        json!({"subtab_id":before.active_id,"subtab_revision":before.revision,"concurrency":3}),
    );
    let checkpoint = std::fs::read(root.join("project-workspace.json")).unwrap();
    let record = registry.lookup(revoked.id()).unwrap();
    registry
        .set_permissions(
            revoked.id(),
            record.revision,
            vec![crate::remote::auth::Capability::Read],
            vec![project.clone()],
        )
        .unwrap();
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &revoked, &quota, false)
            .unwrap()
            .code,
        Some(ErrorCode::Unauthorized)
    );
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, true)
            .unwrap()
            .code,
        Some(ErrorCode::Busy)
    );
    for value in [json!(0), json!(65), json!(1.0), json!("3")] {
        let mut invalid = quota.clone();
        if let Message::Request { arguments, .. } = &mut invalid.payload {
            arguments["concurrency"] = value;
        }
        assert_eq!(
            controller
                .dispatch_quota(&mut pool, &registry, &device, &invalid, false)
                .unwrap()
                .code,
            Some(ErrorCode::InvalidRequest)
        );
    }
    assert_eq!(
        std::fs::read(root.join("project-workspace.json")).unwrap(),
        checkpoint
    );
    let pending = controller
        .dispatch_quota(&mut pool, &registry, &device, &quota, false)
        .unwrap();
    assert_eq!(
        pending.execution_state,
        Some(ExecutionState::UnknownOutcome)
    );
    assert_eq!(pool.subtab_state(&project).unwrap(), before);
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap(),
        pending
    );
    let mut other = quota.clone();
    other.id = Some("another-quota".into());
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &other, false)
            .unwrap()
            .code,
        Some(ErrorCode::Busy)
    );
    let new_prompt = request(
        &pool,
        "pending-fenced-task",
        Operation::Prompt,
        json!({"text":"no-new-task", "subtab_id":before.active_id,"subtab_revision":before.revision}),
    );
    assert_eq!(
        controller
            .dispatch_prompt(&mut pool, &registry, &device, &new_prompt, false)
            .code,
        Some(ErrorCode::ResourceLimit)
    );
    let mut changed = quota.clone();
    if let Message::Request { arguments, .. } = &mut changed.payload {
        arguments["concurrency"] = json!(2);
    }
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &changed, false)
            .unwrap()
            .code,
        Some(ErrorCode::RequestIdConflict)
    );
    controller.poll(&mut pool);
    let deadline = Instant::now() + Duration::from_secs(3);
    let receipt = loop {
        let value = controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap();
        if value.execution_state == Some(ExecutionState::Succeeded) {
            break value;
        }
        assert!(Instant::now() < deadline, "{value:?}");
        controller.poll(&mut pool);
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap(),
        receipt
    );
    assert_eq!(pool.subtab_state(&project).unwrap().tabs[0].concurrency, 3);
    assert_eq!(controller.lanes[&key].runner.configured_quota(), 3);
    assert_eq!(
        controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false),
        accepted
    );
    let state = pool.subtab_state(&project).unwrap();
    let next = request(
        &pool,
        "after-resize",
        Operation::Prompt,
        json!({"text":"after-resize-task","subtab_id":state.active_id,"subtab_revision":state.revision}),
    );
    assert_eq!(
        controller
            .dispatch_prompt(&mut pool, &registry, &device, &next, false)
            .execution_state,
        Some(ExecutionState::Accepted)
    );
    release.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(3);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(entered.load(Ordering::Acquire), 2);
    assert!(master.lock().unwrap().session().turns().is_empty());
    assert_eq!(
        HostAdapter::dispatch_owned(&mut pool, &registry, &device, quota.clone()),
        receipt
    );
    registry.revoke(device.id()).unwrap();
    assert_eq!(
        HostAdapter::dispatch_owned(&mut pool, &registry, &device, quota).code,
        Some(ErrorCode::Unauthorized)
    );
}

#[test]
fn revoke_after_runtime_submission_cannot_commit_on_retry_or_background_poll() {
    use crate::remote::protocol::ExecutionState;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master).unwrap();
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
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let started = Arc::new(AtomicBool::new(false));
    let entered = started.clone();
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &before.active_id,
        RuntimeConfig {
            event_capacity: 1,
            ..RuntimeConfig::default()
        },
        move |_, _: WorkerPrompt, token| {
            entered.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !token.is_cancelled() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(AgentError::InvalidTurn("cancelled fixture".into()))
        },
    )
    .unwrap();
    let mut controller = WorktreeHost::default();
    let key = (project.clone(), before.active_id.clone());
    controller.lanes.insert(
        key.clone(),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live: Arc::new(crate::remote::live_text::LivePromptText::default()),
        },
    );
    let prompt = request(
        &pool,
        "held",
        Operation::Prompt,
        json!({"text":"held","subtab_id":before.active_id,"subtab_revision":before.revision}),
    );
    controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !started.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let quota = request(
        &pool,
        "revoked-quota",
        Operation::SetConcurrency,
        json!({"subtab_id":before.active_id,"subtab_revision":before.revision,"concurrency":2}),
    );
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap()
            .execution_state,
        Some(ExecutionState::UnknownOutcome)
    );
    registry.revoke(device.id()).unwrap();
    controller.poll(&mut pool);
    let deadline = Instant::now() + Duration::from_secs(3);
    while controller.lanes[&key].runner.applied_concurrency() != 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap()
            .code,
        Some(ErrorCode::Unauthorized)
    );
    assert_eq!(pool.subtab_state(&project).unwrap(), before);
    assert_eq!(pool.unresolved_quota_intents().len(), 1);
    assert!(controller.lanes[&key].runner.quota_change_pending());
    let replacement_device = phone(&registry, &project);
    let mut competing = quota.clone();
    competing.id = Some("replacement-device-quota".into());
    let checkpoint = std::fs::read(root.join("project-workspace.json")).unwrap();
    assert_eq!(
        super::super::subtab::mutate(&mut pool, &registry, &replacement_device, &competing),
        Err(ErrorCode::Busy)
    );
    assert_eq!(
        std::fs::read(root.join("project-workspace.json")).unwrap(),
        checkpoint
    );
    controller.shutdown(&pool, Instant::now() + Duration::from_secs(1));
    pool.retire_worker_owners(&project).unwrap();
    pool.reconcile_quota_intent(device.id(), "revoked-quota")
        .unwrap();
    assert_eq!(pool.subtab_state(&project).unwrap().tabs[0].concurrency, 2);
}

#[test]
fn completed_tasks_do_not_retire_an_unconfirmed_quota_and_exact_retry_releases_lane() {
    use crate::remote::protocol::ExecutionState;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let initial = pool.subtab_state(&project).unwrap();
    pool.commit_subtabs(
        &project,
        initial.revision,
        initial.rename(&initial.active_id, "persisted").unwrap(),
    )
    .unwrap();
    let state = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let live = Arc::new(crate::remote::live_text::LivePromptText::default());
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &state.active_id,
        RuntimeConfig {
            event_capacity: 1,
            ..RuntimeConfig::default()
        },
        |worker, job: WorkerPrompt, token| {
            worker
                .agent()
                .lock()
                .unwrap()
                .process_with_cancel(crate::core::TurnInputRequest::new(job.text), || {
                    token.is_cancelled()
                })
        },
    )
    .unwrap();
    let key = (project.clone(), state.active_id.clone());
    let mut controller = WorktreeHost::default();
    controller.lanes.insert(
        key.clone(),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live,
        },
    );
    let prompt = request(
        &pool,
        "quick-task",
        Operation::Prompt,
        json!({"text":"quick-task-output","subtab_id":state.active_id,"subtab_revision":state.revision}),
    );
    assert_eq!(
        controller
            .dispatch_prompt(&mut pool, &registry, &device, &prompt, false)
            .execution_state,
        Some(ExecutionState::Accepted)
    );
    let quota = request(
        &pool,
        "after-completion-quota",
        Operation::SetConcurrency,
        json!({"subtab_id":state.active_id,"subtab_revision":state.revision,"concurrency":2}),
    );
    assert_eq!(
        controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap()
            .execution_state,
        Some(ExecutionState::UnknownOutcome)
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while !controller.lanes[&key].progress.finished() {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        controller.busy(&project),
        "finished tasks must not destroy pending application receipt"
    );
    assert_eq!(pool.subtab_state(&project).unwrap(), state);
    assert!(controller.lanes[&key].runner.quota_change_pending());
    assert_eq!(pool.unresolved_quota_intents().len(), 1);
    let receipt = loop {
        let value = controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap();
        if value.execution_state == Some(ExecutionState::Succeeded) {
            break value;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    controller.poll(&mut pool);
    assert!(!controller.busy(&project));
    assert!(pool.worker_handles(&project).is_empty());
    assert!(pool.unresolved_quota_intents().is_empty());
    assert_eq!(
        HostAdapter::dispatch_owned(&mut pool, &registry, &device, quota.clone()),
        receipt
    );
    let values = controller.listing(&pool, device.id(), &project);
    assert!(
        values
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["request_id"] == "quick-task" && value["state"] == "succeeded")
    );
    let bytes = std::fs::read(root.join("project-workspace.json")).unwrap();
    let owner = pool.active();
    drop(controller);
    drop(pool);
    let mut restored = ProjectOwnerPool::new(owner).unwrap();
    restored.restore_checkpoint().unwrap();
    assert_eq!(
        restored.subtab_state(&project).unwrap().tabs[0].concurrency,
        2
    );
    assert_eq!(
        HostAdapter::dispatch_owned(&mut restored, &registry, &device, quota),
        receipt
    );
    assert_eq!(
        std::fs::read(root.join("project-workspace.json")).unwrap(),
        bytes
    );
    assert!(master.lock().unwrap().session().turns().is_empty());
}

#[test]
fn remote_lowering_preserves_active_writers_and_queued_jobs_follow_new_quota() {
    use crate::remote::protocol::ExecutionState;
    use std::sync::mpsc;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let initial = pool.subtab_state(&project).unwrap();
    pool.commit_subtabs(
        &project,
        initial.revision,
        initial.set_concurrency(&initial.active_id, 3).unwrap(),
    )
    .unwrap();
    let state = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let gates = Arc::new((Mutex::new(vec![false; 5]), std::sync::Condvar::new()));
    let releases = gates.clone();
    let (entered, starts) = mpsc::channel();
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &state.active_id,
        RuntimeConfig::default(),
        move |worker, job: WorkerPrompt, token| {
            let index: usize = job.text.parse().unwrap();
            let mut agent = worker.agent().lock().unwrap();
            entered
                .send((index, agent.session().session_id().to_owned()))
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut ready = releases.0.lock().unwrap();
            while !ready[index] && !token.is_cancelled() {
                assert!(Instant::now() < deadline);
                ready = releases
                    .1
                    .wait_timeout(ready, Duration::from_millis(5))
                    .unwrap()
                    .0;
            }
            drop(ready);
            agent.process_with_cancel(
                crate::core::TurnInputRequest::new(format!("lowered-job-{index}")),
                || token.is_cancelled(),
            )
        },
    )
    .unwrap();
    let key = (project.clone(), state.active_id.clone());
    let mut controller = WorktreeHost::default();
    controller.lanes.insert(
        key.clone(),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live: Arc::new(crate::remote::live_text::LivePromptText::default()),
        },
    );
    let requests: Vec<_> = (0..5).map(|index| request(&pool, &format!("job-{index}"), Operation::Prompt,
        json!({"text":index.to_string(),"subtab_id":state.active_id,"subtab_revision":state.revision}))).collect();
    for prompt in &requests {
        assert_eq!(
            controller
                .dispatch_prompt(&mut pool, &registry, &device, prompt, false)
                .execution_state,
            Some(ExecutionState::Accepted)
        );
    }
    let initial_starts: Vec<_> = (0..3)
        .map(|_| starts.recv_timeout(Duration::from_secs(3)).unwrap())
        .collect();
    assert_eq!(
        initial_starts
            .iter()
            .map(|(_, session)| session)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        3
    );
    let quota = request(
        &pool,
        "lower-to-one",
        Operation::SetConcurrency,
        json!({"subtab_id":state.active_id,"subtab_revision":state.revision,"concurrency":1}),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let value = controller
            .dispatch_quota(&mut pool, &registry, &device, &quota, false)
            .unwrap();
        if value.execution_state == Some(ExecutionState::Succeeded) {
            break;
        }
        assert_eq!(value.execution_state, Some(ExecutionState::UnknownOutcome));
        assert!(Instant::now() < deadline);
        controller.poll(&mut pool);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(controller.lanes[&key].runner.applied_concurrency(), 1);
    assert_eq!(controller.lanes[&key].runner.quota(), 3);
    assert_eq!(pool.worker_handles(&project).len(), 3);
    let release = |index| {
        gates.0.lock().unwrap()[index] = true;
        gates.1.notify_all();
    };
    for index in 0..2 {
        release(index);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            controller.poll(&mut pool);
            let values = controller.listing(&pool, device.id(), &project);
            if values.as_array().unwrap().iter().any(|value| {
                value["request_id"] == format!("job-{index}") && value["state"] == "succeeded"
            }) {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            starts.recv_timeout(Duration::from_millis(30)).is_err(),
            "new starts wait while live count >= lowered limit"
        );
    }
    release(2);
    assert_eq!(starts.recv_timeout(Duration::from_secs(3)).unwrap().0, 3);
    assert!(starts.recv_timeout(Duration::from_millis(30)).is_err());
    release(3);
    assert_eq!(starts.recv_timeout(Duration::from_secs(3)).unwrap().0, 4);
    release(4);
    let deadline = Instant::now() + Duration::from_secs(3);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let values = controller.listing(&pool, device.id(), &project);
    for index in 0..5 {
        assert!(
            values
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value["request_id"] == format!("job-{index}")
                    && value["state"] == "succeeded")
        );
    }
    assert!(pool.worker_handles(&project).is_empty());
    assert_eq!(pool.subtab_state(&project).unwrap().tabs[0].concurrency, 1);
    assert!(master.lock().unwrap().session().turns().is_empty());
}
