#![cfg(test)]

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use base64::Engine;
use serde_json::{Value, json};

use super::test_helpers::{phone, request};
use super::{Lane, LocalCancelReport, Runner, WorktreeHost};
use crate::remote::{
    auth::DeviceRegistry,
    host_adapter::HostAdapter,
    protocol::{Envelope, ErrorCode, Message, Operation},
};
use crate::worktree::{worker_progress::WorkerProgress, worktree_runner::WorkerPrompt};
use crate::{
    core::{Agent, AgentError},
    project_workspace::ProjectOwnerPool,
    runtime::RuntimeConfig,
    session::SessionStore,
};

#[test]
fn desktop_cancel_targets_one_subtab_across_devices_and_retains_noncooperative_ownership() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("sibling")).unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let initial = pool.subtab_state(&project).unwrap();
    let main = initial.active_id.clone();
    let two = initial
        .add_directory(&project, &root, &root.join("sibling"), "sibling")
        .unwrap();
    let sibling = two.active_id.clone();
    pool.commit_subtabs(&project, initial.revision, two)
        .unwrap();
    let state = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let devices = [phone(&registry, &project), phone(&registry, &project)];
    let release = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cancelled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut controller = WorktreeHost::default();
    for tab in [&main, &sibling] {
        let gate = release.clone();
        let starts = entered.clone();
        let cancels = cancelled.clone();
        let runner = Runner::spawn(
            &mut pool,
            &project,
            tab,
            RuntimeConfig::default(),
            move |_, _: WorkerPrompt, token| {
                starts.fetch_add(1, Ordering::AcqRel);
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut saw_cancel = false;
                while !gate.load(Ordering::Acquire) {
                    if token.is_cancelled() && !saw_cancel {
                        cancels.fetch_add(1, Ordering::AcqRel);
                        saw_cancel = true;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(AgentError::InvalidTurn("controlled worker exit".into()))
            },
        )
        .unwrap();
        controller.lanes.insert(
            (project.clone(), tab.clone()),
            Lane {
                runner,
                progress: WorkerProgress::default(),
                live: Arc::new(crate::remote::live_text::LivePromptText::default()),
            },
        );
    }
    let mut receipts = Vec::new();
    for (device, id, tab) in [
        (&devices[0], "same-id", &main),
        (&devices[1], "same-id", &main),
        (&devices[0], "sibling-job", &sibling),
    ] {
        let prompt = request(
            &pool,
            id,
            Operation::Prompt,
            json!({"text":"wait", "subtab_id":tab, "subtab_revision":state.revision}),
        );
        let response = controller.dispatch_prompt(&mut pool, &registry, device, &prompt, false);
        assert_eq!(
            response.execution_state,
            Some(crate::remote::protocol::ExecutionState::Accepted)
        );
        receipts.push((prompt, device.clone(), response));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while entered.load(Ordering::Acquire) != 2 {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let before = std::fs::read(root.join("project-workspace.json")).unwrap();
    let local = controller.local_status(&pool, &project, &main).unwrap();
    assert_eq!(local.len(), 2);
    assert!(
        local
            .iter()
            .all(|task| task.request == "same-id" && task.runtime_active)
    );
    assert_ne!(local[0].device, local[1].device);
    assert_eq!(
        controller
            .local_status(&pool, &project, &sibling)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        controller.cancel_local(&pool, "foreign", &main),
        Err(ErrorCode::InvalidRequest)
    );
    assert_eq!(
        controller.cancel_local(&pool, &project, "foreign"),
        Err(ErrorCode::InvalidRequest)
    );
    let held_master = master.lock().unwrap();
    assert_eq!(
        controller.local_status(&pool, &project, &main),
        Err(ErrorCode::Busy)
    );
    assert_eq!(
        controller.cancel_local(&pool, &project, &main).unwrap(),
        LocalCancelReport {
            requested: 2,
            deferred: 0
        }
    );
    drop(held_master);
    while cancelled.load(Ordering::Acquire) != 1 {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    // The queued job is cancelled without starting; the running writer ignores cancellation until release.
    controller.poll(&mut pool);
    assert_eq!(entered.load(Ordering::Acquire), 2);
    assert!(controller.busy(&project));
    let pending = controller.listing(&pool, devices[0].id(), &project);
    assert!(
        pending
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["request_id"] == "same-id" && item["state"] == "running"),
        "cancel admission must not synthesize a terminal state"
    );
    assert_eq!(pool.worker_handles(&project).len(), 2);
    assert_eq!(
        std::fs::read(root.join("project-workspace.json")).unwrap(),
        before
    );
    for (prompt, device, response) in &receipts {
        assert_eq!(
            controller.dispatch_prompt(&mut pool, &registry, device, prompt, false),
            *response
        );
    }
    release.store(true, Ordering::Release);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let main_status = super::super::worker_progress::listing(&pool, devices[0].id(), &project);
    assert!(
        main_status
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["request_id"] == "same-id" && item["state"] == "cancelled")
    );
    assert!(
        main_status
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["request_id"] == "sibling-job" && item["state"] == "failed")
    );
    assert_eq!(
        super::super::worker_progress::listing(&pool, devices[1].id(), &project)[0]["state"],
        "cancelled"
    );
    assert!(pool.worker_handles(&project).is_empty());
    let final_status = controller.local_status(&pool, &project, &main).unwrap();
    assert_eq!(final_status.len(), 2);
    assert!(final_status.iter().all(|task| task.state
        == crate::remote::protocol::ExecutionState::Cancelled
        && !task.runtime_active));
    assert_eq!(
        controller.cancel_local(&pool, &project, &main).unwrap(),
        LocalCancelReport::default()
    );
    assert_eq!(cancelled.load(Ordering::Acquire), 1);
}

#[test]
fn phone_listing_retains_later_lane_live_work_before_earlier_lane_terminal_tail() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("sibling")).unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let initial = pool.subtab_state(&project).unwrap();
    let next = initial
        .add_directory(&project, &root, &root.join("sibling"), "sibling")
        .unwrap();
    let mut tabs = [initial.active_id.clone(), next.active_id.clone()];
    tabs.sort();
    pool.commit_subtabs(&project, initial.revision, next)
        .unwrap();
    let state = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let release = Arc::new(AtomicBool::new(false));
    let completed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut controller = WorktreeHost::default();
    for (index, tab) in tabs.iter().enumerate() {
        let gate = release.clone();
        let done = completed.clone();
        let runner = Runner::spawn(
            &mut pool,
            &project,
            tab,
            RuntimeConfig {
                command_capacity: 256,
                event_capacity: 512,
                max_pending: 128,
                ..RuntimeConfig::default()
            },
            move |_, _: WorkerPrompt, token| {
                if index == 1 {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while !gate.load(Ordering::Acquire) && !token.is_cancelled() {
                        assert!(Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                done.fetch_add(1, Ordering::AcqRel);
                Err(AgentError::InvalidTurn("controlled terminal".into()))
            },
        )
        .unwrap();
        controller.lanes.insert(
            (project.clone(), tab.clone()),
            Lane {
                runner,
                progress: WorkerProgress::default(),
                live: Arc::new(crate::remote::live_text::LivePromptText::default()),
            },
        );
    }
    for index in 0..17 {
        let tab = &tabs[usize::from(index == 16)];
        let prompt = request(
            &pool,
            &format!("task-{index}"),
            Operation::Prompt,
            json!({"text":"hold", "subtab_id":tab,"subtab_revision":state.revision}),
        );
        assert_eq!(
            controller
                .dispatch_prompt(&mut pool, &registry, &device, &prompt, false)
                .execution_state,
            Some(crate::remote::protocol::ExecutionState::Accepted)
        );
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while completed.load(Ordering::Acquire) < 16 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let guard = master.lock().unwrap();
    loop {
        controller.poll(&mut pool);
        if controller.lanes[&(project.clone(), tabs[0].clone())]
            .progress
            .local_status(
                &project,
                pool.active_context().session_id.as_str(),
                &tabs[0],
            )
            .iter()
            .all(|task| !task.runtime_active)
        {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let wire = controller.listing(&pool, device.id(), &project);
    assert_eq!(wire.as_array().unwrap().len(), 16);
    assert_eq!(wire[0]["request_id"], "task-16");
    assert_eq!(wire[0]["runtime_active"], true);
    assert!(
        wire.as_array().unwrap()[1..]
            .iter()
            .all(|task| task["state"] == "failed" && task.get("runtime_active").is_none())
    );
    drop(guard);
    release.store(true, Ordering::Release);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(pool.worker_handles(&project).is_empty());
}

#[test]
fn phone_can_cancel_ambiguous_progress_only_while_original_runtime_is_alive() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let tabs = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let foreign = phone(&registry, &project);
    let entered = Arc::new(AtomicBool::new(false));
    let started = entered.clone();
    let release = Arc::new(AtomicBool::new(false));
    let gate = release.clone();
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &tabs.active_id,
        RuntimeConfig::default(),
        move |_, _: WorkerPrompt, token| {
            started.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !token.is_cancelled() && !gate.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(AgentError::InvalidTurn("controlled exit".into()))
        },
    )
    .unwrap();
    let mut controller = WorktreeHost::default();
    controller.lanes.insert(
        (project.clone(), tabs.active_id.clone()),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live: Arc::new(crate::remote::live_text::LivePromptText::default()),
        },
    );
    let prompt = request(
        &pool,
        "ambiguous-runtime",
        Operation::Prompt,
        json!({"text":"hold", "subtab_id":tabs.active_id,"subtab_revision":tabs.revision}),
    );
    let admitted = controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false);
    assert_eq!(
        admitted.execution_state,
        Some(crate::remote::protocol::ExecutionState::Accepted)
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !entered.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    // Replace the path while preserving the original inode to force a progress append refusal.
    let path = master.lock().unwrap().session().path().to_owned();
    let original = path.with_extension("original");
    std::fs::rename(&path, &original).unwrap();
    std::fs::write(&path, "foreign journal\n").unwrap();
    controller.poll(&mut pool);
    let statuses = controller.listing(&pool, device.id(), &project);
    assert_eq!(statuses[0]["state"], "unknown_outcome");
    assert_eq!(statuses[0]["runtime_active"], true);
    assert!(
        controller
            .listing(&pool, foreign.id(), &project)
            .as_array()
            .unwrap()
            .is_empty()
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&original, &path).unwrap();
    let cancel = request(
        &pool,
        "cancel-ambiguous-runtime",
        Operation::Cancel,
        json!({"request_id":"ambiguous-runtime"}),
    );
    assert_eq!(
        controller
            .cancel(&mut pool, &registry, &foreign, &cancel)
            .unwrap()
            .code,
        Some(ErrorCode::OwnerMismatch)
    );
    let receipt = controller
        .cancel(&mut pool, &registry, &device, &cancel)
        .unwrap();
    assert_eq!(
        receipt.execution_state,
        Some(crate::remote::protocol::ExecutionState::Accepted)
    );
    assert_eq!(
        controller
            .cancel(&mut pool, &registry, &device, &cancel)
            .unwrap(),
        receipt
    );
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false),
        admitted
    );
    let restored = controller.listing(&pool, device.id(), &project);
    assert_eq!(restored[0]["state"], "unknown_outcome");
    assert!(restored[0].get("runtime_active").is_none());
    assert!(
        controller
            .cancel(&mut pool, &registry, &device, &cancel)
            .is_none()
    );
    assert!(pool.worker_handles(&project).is_empty());
    let session = pool.active_context().session_id.clone();
    master.lock().unwrap().session_mut().append_event(json!({"type":"remote_worker_progress_v1","device_id":device.id(),
        "request_id":"stale-forged-live","project_id":project,"session_id":session,"subtab_id":tabs.active_id,
        "state":"unknown_outcome","runtime_active":true})).unwrap();
    let stale = controller.listing(&pool, device.id(), &project);
    assert!(
        stale
            .as_array()
            .unwrap()
            .iter()
            .all(|status| status.get("runtime_active").is_none()),
        "durable flags cannot prove runtime ownership"
    );
    release.store(true, Ordering::Release);
}

#[test]
fn exact_slot_reads_ignore_oversized_sibling_journals_and_refuse_wrong_runtime_identity() {
    use crate::backend::{
        Backend, BackendError, Completion, CompletionRequest, ProviderEvent, RequestControl,
    };
    struct Held(Arc<AtomicBool>, Arc<AtomicBool>);
    impl Backend for Held {
        fn complete(&self, _: CompletionRequest<'_>) -> Result<Completion, BackendError> {
            Ok(Completion::text("held answer"))
        }
        fn complete_with_request_control(
            &self,
            request: CompletionRequest<'_>,
            control: &mut RequestControl<'_>,
            sink: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
        ) -> Result<Completion, BackendError> {
            self.1.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !self.0.load(Ordering::Acquire) {
                control.check_cancelled()?;
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            self.complete_with_control(request, &|| control.check_cancelled().is_err(), sink)
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let state = pool.subtab_state(&project).unwrap();
    pool.commit_subtabs(
        &project,
        state.revision,
        state.set_concurrency(&state.active_id, 2).unwrap(),
    )
    .unwrap();
    let state = pool.subtab_state(&project).unwrap();
    let worker = pool.worker_owner(&project, &state.active_id, 0).unwrap();
    let sibling_path = worker.agent().lock().unwrap().session().path().to_owned();
    let release = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(AtomicBool::new(false));
    *worker.agent().lock().unwrap() = Agent::new(
        SessionStore::open_existing_writable(&sibling_path).unwrap(),
        Box::new(Held(release.clone(), entered.clone())),
    );
    worker.agent().lock().unwrap().set_tools(
        crate::tools::ToolRegistry::with_all_builtins().unwrap(),
        crate::tools::ToolContext::new(&root).unwrap(),
        crate::tools::SideEffectPolicy::read_only(),
    );
    drop(worker);
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let foreign = phone(&registry, &project);
    let mut controller = WorktreeHost::default();
    for (index, phone) in [(&foreign, "held-sibling"), (&device, "slot-one-output")]
        .into_iter()
        .enumerate()
    {
        let (phone, id) = phone;
        let prompt = request(
            &pool,
            id,
            Operation::Prompt,
            json!({"text":id,"subtab_id":state.active_id,"subtab_revision":state.revision}),
        );
        assert_eq!(
            controller
                .dispatch_prompt(&mut pool, &registry, phone, &prompt, false)
                .execution_state,
            Some(crate::remote::protocol::ExecutionState::Accepted)
        );
        if index == 0 {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !entered.load(Ordering::Acquire) {
                controller.poll(&mut pool);
                assert!(
                    Instant::now() < deadline,
                    "{}",
                    controller.listing(&pool, foreign.id(), &project)
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        controller.poll(&mut pool);
        let values = controller.listing(&pool, device.id(), &project);
        if values
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["state"] == "succeeded")
        {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    release.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(3);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let sibling_bytes = std::fs::read(&sibling_path).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&sibling_path)
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    let mut read = request(
        &pool,
        "exact-slot-read",
        Operation::TranscriptRead,
        json!({"request_id":"slot-one-output","view":"history","offset":0,"digest":null}),
    );
    read.required_owner = None;
    read.expected_revision = None;
    let page = crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap();
    assert_eq!(page["total_turns"], 2);
    let projected = controller.listing(&pool, device.id(), &project);
    for field in ["worker_slot", "worker_session_id", "history_digest"] {
        assert!(projected[0].get(field).is_none());
    }
    assert!(page.to_string().contains("slot-one-output"));
    assert!(!page.to_string().contains("held-sibling"));
    let original = master
        .lock()
        .unwrap()
        .session()
        .events()
        .iter()
        .rev()
        .find(|event| {
            event["request_id"] == "slot-one-output" && event["type"] == "remote_worker_progress_v1"
        })
        .unwrap()
        .clone();
    assert_eq!(original["worker_slot"], 1);
    for value in [json!(64), json!(1.0), json!("1"), Value::Null] {
        let mut wrong = original.clone();
        wrong["worker_slot"] = value;
        master
            .lock()
            .unwrap()
            .session_mut()
            .append_event(wrong)
            .unwrap();
        assert_eq!(
            crate::remote::transcript::read(&pool, &registry, &device, &read),
            Err(ErrorCode::InvalidRequest)
        );
    }
    let mut wrong = original.clone();
    wrong["worker_session_id"] = json!("different-worker-session");
    master
        .lock()
        .unwrap()
        .session_mut()
        .append_event(wrong)
        .unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read),
        Err(ErrorCode::InvalidRequest)
    );
    master
        .lock()
        .unwrap()
        .session_mut()
        .append_event(original)
        .unwrap();
    drop(pool);
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap(),
        page
    );
    std::fs::write(&sibling_path, sibling_bytes).unwrap();
    assert!(pool.worker_handles(&project).is_empty());
}

#[test]
#[ignore = "requires current Android JVM classes; executed by source checker"]
fn android_reads_production_multi_page_tool_loop() {
    use crate::backend::{
        Backend, BackendError, Completion, CompletionRequest, ProviderEvent, RequestControl,
    };
    use crate::tools::{SideEffectPolicy, ToolCall, ToolContext, ToolRegistry};
    struct Scripted;
    impl Backend for Scripted {
        fn complete(&self, request: CompletionRequest<'_>) -> Result<Completion, BackendError> {
            let count = request
                .turns
                .iter()
                .filter(|turn| turn.role == crate::core::TurnRole::Tool)
                .count();
            if count == 9 {
                return Ok(Completion::text("Final tool-backed answer"));
            }
            let mut completion = Completion::text(format!("Reading file {count}"));
            completion.tool_calls.push(ToolCall {
                id: format!("read-{count}"),
                name: "read_file".into(),
                arguments: json!({"path":format!("{}evidence-{count}.txt", "./".repeat(300))}),
            });
            Ok(completion)
        }
        fn complete_with_request_control(
            &self,
            request: CompletionRequest<'_>,
            control: &mut RequestControl<'_>,
            sink: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
        ) -> Result<Completion, BackendError> {
            control.check_cancelled()?;
            self.complete_with_control(request, &|| control.check_cancelled().is_err(), sink)
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for index in 0..9 {
        std::fs::write(
            root.join(format!("evidence-{index}.txt")),
            "Tool content\nAPI_KEY=PRIVATE_TOOL_LOOP_SECRET",
        )
        .unwrap();
    }
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let tabs = pool.subtab_state(&project).unwrap();
    let worker = pool.worker_owner(&project, &tabs.active_id, 0).unwrap();
    let path = worker.agent().lock().unwrap().session().path().to_owned();
    let mut agent = Agent::new(
        SessionStore::open_existing_writable(&path).unwrap(),
        Box::new(Scripted),
    );
    agent.set_tools(
        ToolRegistry::with_all_builtins().unwrap(),
        ToolContext::new(&root).unwrap(),
        SideEffectPolicy::read_only(),
    );
    *worker.agent().lock().unwrap() = agent;
    drop(worker);
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let foreign = phone(&registry, &project);
    let prompt = request(
        &pool,
        "tool-loop",
        Operation::Prompt,
        json!({"text":"Read evidence.txt nine times", "subtab_id":tabs.active_id,"subtab_revision":tabs.revision}),
    );
    let mut controller = WorktreeHost::default();
    let accepted = controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false);
    assert_eq!(
        accepted.execution_state,
        Some(crate::remote::protocol::ExecutionState::Accepted)
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    let journal = std::fs::read(&path).unwrap();
    let master_journal = std::fs::read(master.lock().unwrap().session().path()).unwrap();
    let mut listing_request = request(&pool, "listing", Operation::WorkspaceList, json!({}));
    listing_request.required_owner = None;
    listing_request.expected_revision = None;
    let listing = crate::remote::host_adapter::HostAdapter::dispatch_owned(
        &mut pool,
        &registry,
        &device,
        listing_request,
    );
    let Message::Response { mut result } = listing.payload else {
        panic!("listing")
    };
    result["projects"][0]["worker_statuses"] = controller.listing(&pool, device.id(), &project);
    let mut snapshot = request(&pool, "snapshot", Operation::Inspect, json!({}));
    snapshot.required_owner = None;
    snapshot.expected_revision = None;
    let snapshot = crate::remote::host_adapter::HostAdapter::dispatch_owned(
        &mut pool, &registry, &device, snapshot,
    );
    let Message::Response { result: snapshot } = snapshot.payload else {
        panic!("snapshot")
    };
    let java = std::env::var("ZENPI_ANDROID_INTEROP_JAVA").unwrap();
    let cp = std::env::var("ZENPI_ANDROID_INTEROP_CLASSPATH").unwrap();
    let seed_path = root.join("seed.json");
    let command_path = root.join("command.frame");
    let result_path = root.join("result.json");
    let run_java = |phase: &str| {
        let mut child = std::process::Command::new(&java)
            .args([
                format!("-Dzenpi.workertool.phase={phase}"),
                format!("-Dzenpi.workertool.seed={}", seed_path.display()),
                format!("-Dzenpi.workertool.command={}", command_path.display()),
                format!("-Dzenpi.workertool.results={}", result_path.display()),
                "-cp".into(),
                cp.clone(),
                "org.junit.runner.JUnitCore".into(),
                "zenpi.AndroidRustWorkerToolTest".into(),
            ])
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "Android {phase}");
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("Android deadline");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mut histories = Vec::<Value>::new();
    let mut evidence = Vec::new();
    for mode in ["history", "history", "arguments"] {
        let arguments =
            serde_json::to_string(&json!({"path":format!("{}evidence-0.txt","./".repeat(300))}))
                .unwrap();
        std::fs::write(&seed_path,serde_json::to_vec(&json!({"mode":mode,"listing":result,"snapshot":snapshot,"histories":histories,"arguments":arguments})).unwrap()).unwrap();
        run_java("generate");
        let bytes = std::fs::read(&command_path).unwrap();
        let mut input = bytes.as_slice();
        let command = crate::remote::frame::read_frame(&mut input)
            .unwrap()
            .unwrap();
        assert!(input.is_empty());
        let value = crate::remote::transcript::read(&pool, &registry, &device, &command).unwrap();
        assert!(!value.to_string().contains("PRIVATE_TOOL_LOOP_SECRET"));
        if mode == "history" {
            assert_eq!(value["total_turns"], 20);
            for turn in value["turns"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|turn| turn["role"] == "tool")
            {
                assert!(
                    turn["content"].as_str().unwrap().contains("Tool content"),
                    "real read_file did not succeed: {}",
                    turn["content"]
                );
            }
        }
        let mut exchanges = Vec::new();
        let mut retain = |sent: &Envelope, receipt: &Envelope| {
            use base64::engine::general_purpose::STANDARD;
            let mut wire = Vec::new();
            crate::remote::frame::write_frame(&mut wire, receipt).unwrap();
            exchanges.push(
                json!({"request":sent,"code":receipt.code,"wire_base64":STANDARD.encode(wire)}),
            );
        };
        let mut response = Envelope::new(
            crate::remote::protocol::Channel::Control,
            Message::Response {
                result: value.clone(),
            },
        );
        response.id = command.id.clone();
        response.execution_state = Some(crate::remote::protocol::ExecutionState::Succeeded);
        retain(&command, &response);
        let code =
            crate::remote::transcript::read(&pool, &registry, &foreign, &command).unwrap_err();
        assert_eq!(code, ErrorCode::InvalidRequest);
        retain(&command, &HostAdapter::failure(&command, code));
        if mode == "arguments" {
            let mut changed = command.clone();
            if let Message::Request { arguments, .. } = &mut changed.payload {
                arguments["tool_call_id"] = json!("foreign");
            }
            let code =
                crate::remote::transcript::read(&pool, &registry, &device, &changed).unwrap_err();
            assert_eq!(code, ErrorCode::InvalidRequest);
            retain(&changed, &HostAdapter::failure(&changed, code));
        }
        if mode == "history" && !histories.is_empty() {
            let mut stale = command.clone();
            if let Message::Request { arguments, .. } = &mut stale.payload {
                arguments["digest"] = json!("0".repeat(64));
            }
            let code =
                crate::remote::transcript::read(&pool, &registry, &device, &stale).unwrap_err();
            assert_eq!(code, ErrorCode::RevisionConflict);
            retain(&stale, &HostAdapter::failure(&stale, code));
        }
        std::fs::write(
            &result_path,
            serde_json::to_vec(&json!({"exchanges":exchanges})).unwrap(),
        )
        .unwrap();
        run_java("validate");
        evidence.push(json!({"mode":mode,"exchanges":exchanges}));
        if mode == "history" {
            histories.push(value);
        }
        assert_eq!(std::fs::read(&path).unwrap(), journal);
        assert_eq!(
            std::fs::read(master.lock().unwrap().session().path()).unwrap(),
            master_journal
        );
    }
    controller.shutdown(&pool, Instant::now() + Duration::from_secs(2));
    assert!(master.lock().unwrap().session().turns().is_empty());
    if let Ok(path) = std::env::var("ZENPI_ANDROID_WORKER_TOOL_OUTPUT") {
        std::fs::write(path,serde_json::to_vec_pretty(&json!({"fixture_only":true,"steps":evidence,"real_read_file_calls":9,"worker_journal_unchanged":true})).unwrap()).unwrap();
    }
}

#[test]
fn production_worker_history_contains_real_tool_loop_without_other_task_messages() {
    use crate::backend::{
        Backend, BackendError, Completion, CompletionRequest, ProviderEvent, RequestControl,
    };
    use crate::tools::{SideEffectPolicy, ToolCall, ToolContext, ToolRegistry};
    struct Scripted;
    impl Backend for Scripted {
        fn complete(&self, request: CompletionRequest<'_>) -> Result<Completion, BackendError> {
            if request
                .turns
                .iter()
                .any(|turn| turn.role == crate::core::TurnRole::Tool)
            {
                Ok(Completion::text("Final tool-backed answer"))
            } else {
                let mut completion = Completion::text("Reading the task file");
                completion.tool_calls.push(ToolCall {
                    id: "read-task-file".into(),
                    name: "read_file".into(),
                    arguments: json!({"path":"evidence.txt"}),
                });
                Ok(completion)
            }
        }
        fn complete_with_request_control(
            &self,
            request: CompletionRequest<'_>,
            control: &mut RequestControl<'_>,
            sink: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
        ) -> Result<Completion, BackendError> {
            control.check_cancelled()?;
            self.complete_with_control(request, &|| control.check_cancelled().is_err(), sink)
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::write(
        root.join("evidence.txt"),
        "Tool content\nAPI_KEY=PRIVATE_TOOL_HISTORY",
    )
    .unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let state = pool.subtab_state(&project).unwrap();
    let worker = pool.worker_owner(&project, &state.active_id, 0).unwrap();
    let path = worker.agent().lock().unwrap().session().path().to_owned();
    let mut agent = Agent::new(
        SessionStore::open_existing_writable(&path).unwrap(),
        Box::new(Scripted),
    );
    agent.set_tools(
        ToolRegistry::with_all_builtins().unwrap(),
        ToolContext::new(&root).unwrap(),
        SideEffectPolicy::read_only(),
    );
    *worker.agent().lock().unwrap() = agent;
    drop(worker);
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let prompt = request(
        &pool,
        "tool-history-task",
        Operation::Prompt,
        json!({"text":"Read evidence.txt","subtab_id":state.active_id,"subtab_revision":state.revision}),
    );
    let mut controller = WorktreeHost::default();
    assert_eq!(
        controller
            .dispatch_prompt(&mut pool, &registry, &device, &prompt, false)
            .execution_state,
        Some(crate::remote::protocol::ExecutionState::Accepted)
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut read = request(
        &pool,
        "read-tool-history",
        Operation::TranscriptRead,
        json!({"request_id":"tool-history-task","view":"history","offset":0,"digest":null}),
    );
    read.required_owner = None;
    read.expected_revision = None;
    let page = crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap();
    let turns = page["turns"].as_array().unwrap();
    assert_eq!(
        turns
            .iter()
            .map(|turn| turn["role"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["user", "assistant", "tool", "assistant"]
    );
    assert!(
        turns[2]["content"]
            .as_str()
            .unwrap()
            .contains("Tool content")
    );
    assert!(!page.to_string().contains("PRIVATE_TOOL_HISTORY"));
    assert_eq!(turns[1]["tool_calls"][0]["name"], "read_file");
    assert_eq!(turns[1]["tool_calls"][0]["id"], "read-task-file");
    assert!(
        turns[1]["tool_calls"][0]["arguments_preview"]
            .as_str()
            .unwrap()
            .contains("evidence.txt")
    );
    for field in [
        "execution",
        "policy_digest",
        "worker_binding",
        "metadata_digest",
    ] {
        assert!(!page.to_string().contains(field));
    }
    assert_eq!(turns[3]["content"], "Final tool-backed answer");
    assert!(pool.worker_handles(&project).is_empty());
    assert!(master.lock().unwrap().session().turns().is_empty());
    let mut arguments_read = read.clone();
    arguments_read.payload = Message::Request {
        operation: Operation::TranscriptRead,
        arguments: json!({"request_id":"tool-history-task","turn_id":turns[1]["id"],"tool_call_id":"read-task-file","offset":0,"digest":null}),
    };
    let arguments_page =
        crate::remote::transcript::read(&pool, &registry, &device, &arguments_read).unwrap();
    assert_eq!(arguments_page["text"], "{\"path\":\"evidence.txt\"}");
    assert_eq!(arguments_page["tool_name"], "read_file");
    let foreign = phone(&registry, &project);
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &foreign, &arguments_read),
        Err(ErrorCode::InvalidRequest)
    );
    for change in [
        json!({"tool_call_id":"foreign"}),
        json!({"turn_id":turns[0]["id"]}),
        json!({"turn_id":turns[3]["id"]}),
        json!({"view":"history"}),
        json!({"extra":true}),
    ] {
        let mut invalid = arguments_read.clone();
        if let Message::Request { arguments, .. } = &mut invalid.payload {
            arguments
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
        }
        assert_eq!(
            crate::remote::transcript::read(&pool, &registry, &device, &invalid),
            Err(ErrorCode::InvalidRequest)
        );
    }
    let original = std::fs::read(&path).unwrap();
    let mut records: Vec<Value> = original
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    let call_id = turns[1]["id"].as_str().unwrap();
    records
        .iter_mut()
        .find(|record| record["turn"]["id"] == call_id)
        .unwrap()["turn"]["metadata"]["tool_calls"][0]["arguments"]["path"] =
        json!("FOREIGN_TOOL_CALL");
    let mut changed = Vec::new();
    for record in &records {
        serde_json::to_writer(&mut changed, &record).unwrap();
        changed.push(b'\n');
    }
    std::fs::write(&path, changed).unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &arguments_read),
        Err(ErrorCode::InvalidRequest)
    );
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read),
        Err(ErrorCode::InvalidRequest)
    );
    let mut selected = read.clone();
    selected.payload = Message::Request {
        operation: Operation::TranscriptRead,
        arguments: json!({"request_id":"tool-history-task","turn_id":call_id,"offset":0,"digest":null}),
    };
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &selected),
        Err(ErrorCode::InvalidRequest)
    );
    // Rehashing the altered worker manifest cannot change the master's evidence.
    use sha2::{Digest, Sha256};
    let replacement = records
        .iter()
        .find(|record| record["turn"]["id"] == call_id)
        .unwrap()["turn"]["metadata"]
        .clone();
    let binding = records
        .iter_mut()
        .find(|record| record["event"]["type"] == "remote_worker_output_v1")
        .unwrap();
    binding["event"]["history"][1]["metadata_digest"] = json!(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&replacement).unwrap())
    ));
    binding["event"]["history_digest"] = json!(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&binding["event"]["history"]).unwrap())
    ));
    let mut changed = Vec::new();
    for record in &records {
        serde_json::to_writer(&mut changed, record).unwrap();
        changed.push(b'\n');
    }
    std::fs::write(&path, changed).unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read),
        Err(ErrorCode::InvalidRequest)
    );
    std::fs::write(&path, original).unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap(),
        page
    );
    let worker_before = std::fs::read(&path).unwrap();
    let master_path = master.lock().unwrap().session().path().to_owned();
    let master_before = std::fs::read(&master_path).unwrap();
    drop(controller);
    drop(pool);
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    assert_eq!(
        crate::remote::transcript::read(&pool, &registry, &device, &arguments_read).unwrap(),
        arguments_page
    );
    assert_eq!(std::fs::read(&path).unwrap(), worker_before);
    assert_eq!(std::fs::read(&master_path).unwrap(), master_before);
    assert!(pool.worker_handles(&project).is_empty());
    registry.revoke(device.id()).unwrap();
    assert!(crate::remote::transcript::read(&pool, &registry, &device, &arguments_read).is_err());
}
