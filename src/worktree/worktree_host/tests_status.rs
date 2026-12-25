#![cfg(test)]

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use base64::Engine;
use serde_json::json;

use super::test_helpers::{phone, request};
use super::{Lane, Runner, WorktreeHost};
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
#[ignore = "requires current Kotlin JVM classes; executed by source checker"]
fn android_cancel_frame_stops_one_running_worker_and_restores_receipt() {
    use crate::backend::{
        Backend, BackendError, Completion, CompletionRequest, ProviderEvent, RequestControl,
    };
    use crate::remote::protocol::{Channel, ExecutionState};
    use base64::engine::general_purpose::STANDARD;
    use std::sync::atomic::AtomicUsize;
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
    let tabs = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let foreign = phone(&registry, &project);
    let starts = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    struct ControlledBackend {
        starts: Arc<AtomicUsize>,
        cancels: Arc<AtomicUsize>,
        release: Arc<AtomicBool>,
    }
    impl Backend for ControlledBackend {
        fn complete(&self, _: CompletionRequest<'_>) -> Result<Completion, BackendError> {
            panic!("controlled request boundary required")
        }
        fn complete_with_control(
            &self,
            _: CompletionRequest<'_>,
            cancelled: &dyn Fn() -> bool,
            sink: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
        ) -> Result<Completion, BackendError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            sink(ProviderEvent::TextDelta {
                delta: "ACTUAL_WORKER_PREVIEW\n".into(),
            })?;
            let deadline = Instant::now() + Duration::from_secs(30);
            while !self.release.load(Ordering::Acquire) && !cancelled() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            if cancelled() {
                self.cancels.fetch_add(1, Ordering::SeqCst);
                return Err(BackendError::Cancelled);
            }
            Ok(Completion::text("SIBLING_COMPLETED_AFTER_TARGET_CANCEL"))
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
    let mut worker_paths = Vec::new();
    let seed_path = root.join("seed.json");
    let command_path = root.join("command.frame");
    let result_path = root.join("results.json");
    let run_java = |phase| run_worker_cancel_kotlin(&root, phase);
    let mut controller = WorktreeHost::default();
    for tab in [&main, &sibling] {
        let worker = pool.worker_owner(&project, tab, 0).unwrap();
        let path = worker.agent().lock().unwrap().session().path().to_owned();
        let mut agent = Agent::new(
            SessionStore::open_existing_writable(&path).unwrap(),
            Box::new(ControlledBackend {
                starts: starts.clone(),
                cancels: cancels.clone(),
                release: release.clone(),
            }),
        );
        agent.set_attachment_workspace(
            crate::tools::ToolContext::new(worker.execution().tab.root.as_path()).unwrap(),
        );
        *worker.agent().lock().unwrap() = agent;
        worker_paths.push(path);
        drop(worker);
        let live = Arc::new(crate::remote::live_text::LivePromptText::default());
        let runner = Runner::spawn_observed_prompts(
            &mut pool,
            &project,
            tab,
            RuntimeConfig::default(),
            live.clone(),
        )
        .unwrap();
        controller.lanes.insert(
            (project.clone(), tab.clone()),
            Lane {
                runner,
                progress: WorkerProgress::default(),
                live,
            },
        );
    }
    let mut submissions = Vec::new();
    for (id, tab) in [("cancel-target", &main), ("sibling-task", &sibling)] {
        let mut seed = serde_json::Map::new();
        for (name, operation) in [
            ("listing", Operation::WorkspaceList),
            ("snapshot", Operation::Inspect),
            ("subtabs", Operation::SubtabList),
        ] {
            let mut read = request(&pool, name, operation, json!({}));
            read.required_owner = None;
            read.expected_revision = None;
            let response = HostAdapter::dispatch_owned(&mut pool, &registry, &device, read);
            assert_eq!(response.execution_state, Some(ExecutionState::Succeeded));
            let Message::Response { result } = response.payload else {
                panic!("submission view")
            };
            seed.insert(name.into(), result);
        }
        seed.get_mut("listing").unwrap()["projects"][0]["worker_control"] = json!(true);
        seed.insert("target".into(), json!(id));
        seed.insert("submit_tab".into(), json!(tab));
        std::fs::write(&seed_path, serde_json::to_vec(&seed).unwrap()).unwrap();
        run_java("submit");
        let bytes = std::fs::read(&command_path).unwrap();
        let mut input = bytes.as_slice();
        let prompt = crate::remote::frame::read_frame(&mut input)
            .unwrap()
            .unwrap();
        assert!(input.is_empty());
        assert_eq!(prompt.id.as_deref(), Some(id));
        assert!(
            matches!(&prompt.payload,Message::Request { operation:Operation::Prompt,arguments }
            if arguments==&json!({"text":"wait","subtab_id":tab,"subtab_revision":tabs.revision}))
        );
        let accepted = controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false);
        assert_eq!(accepted.execution_state, Some(ExecutionState::Accepted));
        let retry = controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false);
        assert_eq!(retry, accepted);
        submissions.push((prompt, accepted));
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while starts.load(Ordering::SeqCst) != 2 {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    controller.poll(&mut pool);
    let view = |pool: &mut ProjectOwnerPool, operation| {
        let response = HostAdapter::dispatch_owned(
            pool,
            &registry,
            &device,
            Envelope {
                required_owner: None,
                expected_revision: None,
                ..request(pool, "view", operation, json!({}))
            },
        );
        assert_eq!(response.execution_state, Some(ExecutionState::Succeeded));
        let Message::Response { result } = response.payload else {
            panic!("view")
        };
        result
    };
    let mut listed = view(&mut pool, Operation::WorkspaceList);
    listed["projects"][0]["worker_control"] = json!(true);
    listed["projects"][0]["worker_statuses"] = controller.listing(&pool, device.id(), &project);
    let snapshot = view(&mut pool, Operation::Inspect);
    std::fs::write(
        &seed_path,
        serde_json::to_vec(&json!({"listing":listed,"snapshot":snapshot,"target":"cancel-target"}))
            .unwrap(),
    )
    .unwrap();
    run_java("generate");
    let bytes = std::fs::read(&command_path).unwrap();
    let mut input = bytes.as_slice();
    let cancel = crate::remote::frame::read_frame(&mut input)
        .unwrap()
        .unwrap();
    assert!(input.is_empty());
    assert_eq!(cancel.channel, Channel::Control);
    let mut exchanges = Vec::new();
    let mut retain = |command: &Envelope, response: &Envelope| {
        let mut wire = Vec::new();
        crate::remote::frame::write_frame(&mut wire, response).unwrap();
        let wire = STANDARD.encode(wire);
        exchanges.push(json!({"request":command,"code":response.code,"wire_base64":wire}));
        wire
    };
    let refused = controller
        .cancel(&mut pool, &registry, &foreign, &cancel)
        .unwrap();
    assert_eq!(refused.code, Some(ErrorCode::OwnerMismatch));
    retain(&cancel, &refused);
    let mut stale = cancel.clone();
    stale.expected_revision = Some(pool.workspace_revision() + 1);
    let refused = controller
        .cancel(&mut pool, &registry, &device, &stale)
        .unwrap();
    assert_eq!(refused.code, Some(ErrorCode::RevisionConflict));
    retain(&stale, &refused);
    let receipt = controller
        .cancel(&mut pool, &registry, &device, &cancel)
        .unwrap();
    assert_eq!(receipt.execution_state, Some(ExecutionState::Accepted));
    let first = retain(&cancel, &receipt);
    let retry = controller
        .cancel(&mut pool, &registry, &device, &cancel)
        .unwrap();
    assert_eq!(retry, receipt);
    let second = retain(&cancel, &retry);
    loop {
        controller.poll(&mut pool);
        let values = controller.listing(&pool, device.id(), &project);
        if values
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["request_id"] == "cancel-target" && item["state"] == "cancelled")
        {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    let values = controller.listing(&pool, device.id(), &project);
    assert!(
        values
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["request_id"] == "sibling-task" && item["state"] == "running")
    );
    assert_eq!(cancels.load(Ordering::SeqCst), 1);
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    assert!(
        values
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["request_id"] == "sibling-task"
                && item["stream_text"] == "ACTUAL_WORKER_PREVIEW\n"),
        "actual worker preview missing: {values}"
    );
    listed["projects"][0]["worker_statuses"] = values;
    release.store(true, Ordering::Release);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    controller.shutdown(&pool, Instant::now() + Duration::from_secs(2));
    let finished = super::super::worker_progress::listing(&pool, device.id(), &project);
    assert!(
        finished
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["request_id"] == "sibling-task" && item["state"] == "succeeded")
    );
    let target_journal = SessionStore::open_existing(&worker_paths[0]).unwrap();
    assert_eq!(
        target_journal
            .turns()
            .iter()
            .filter(|turn| turn.role == crate::core::TurnRole::User)
            .count(),
        1
    );
    assert!(
        target_journal
            .turns()
            .iter()
            .all(|turn| turn.role != crate::core::TurnRole::Assistant)
    );
    let sibling_journal = SessionStore::open_existing(&worker_paths[1]).unwrap();
    assert_eq!(
        sibling_journal
            .turns()
            .iter()
            .filter(|turn| turn.role == crate::core::TurnRole::Assistant
                && turn.content == "SIBLING_COMPLETED_AFTER_TARGET_CANCEL")
            .count(),
        1
    );
    assert!(master.lock().unwrap().session().turns().is_empty());
    drop(pool);
    drop(master);
    let recovered_master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_existing_writable(root.join("session.jsonl")).unwrap(),
    )));
    let mut restored = ProjectOwnerPool::new(recovered_master.clone()).unwrap();
    restored.restore_checkpoint().unwrap();
    let journal = std::fs::read(root.join("session.jsonl")).unwrap();
    let retry = crate::remote::command::CancelAdmissions.dispatch(
        &mut restored,
        &registry,
        &device,
        &cancel,
        None,
        || panic!("receipt recovery must not cancel a replacement"),
    );
    assert_eq!(retry, receipt);
    let third = retain(&cancel, &retry);
    assert_eq!(std::fs::read(root.join("session.jsonl")).unwrap(), journal);
    assert!(restored.worker_handles(&project).is_empty());
    let mut replay_controller = WorktreeHost::default();
    for (prompt, accepted) in &submissions {
        assert_eq!(
            replay_controller.dispatch_prompt(&mut restored, &registry, &device, prompt, false),
            *accepted
        );
    }
    assert!(restored.worker_handles(&project).is_empty());
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(root.join("session.jsonl")).unwrap(), journal);
    replay_controller.shutdown(&restored, Instant::now() + Duration::from_secs(2));
    let mut security_exchanges = Vec::new();
    let mut capture_security = |command: &Envelope, response: &Envelope| {
        let mut wire = Vec::new();
        crate::remote::frame::write_frame(&mut wire, response).unwrap();
        security_exchanges.push(
            json!({"request":command,"code":response.code,"wire_base64":STANDARD.encode(wire)}),
        );
    };
    let mut replay_controller = WorktreeHost::default();
    for (prompt, _) in &submissions {
        let mut changed = prompt.clone();
        let Message::Request { arguments, .. } = &mut changed.payload else {
            panic!("prompt")
        };
        arguments["text"] = json!("different task with reused identity");
        let refused =
            replay_controller.dispatch_prompt(&mut restored, &registry, &device, &changed, false);
        assert_eq!(refused.code, Some(ErrorCode::RequestIdConflict));
        capture_security(&changed, &refused);
    }
    let mut changed_cancel = cancel.clone();
    let Message::Request { arguments, .. } = &mut changed_cancel.payload else {
        panic!("cancel")
    };
    arguments["request_id"] = json!("sibling-task");
    let refused = crate::remote::command::CancelAdmissions.dispatch(
        &mut restored,
        &registry,
        &device,
        &changed_cancel,
        None,
        || panic!("conflicting retry must not cancel"),
    );
    assert_eq!(refused.code, Some(ErrorCode::RequestIdConflict));
    capture_security(&changed_cancel, &refused);
    registry.revoke(device.id()).unwrap();
    for (prompt, _) in &submissions {
        let refused =
            replay_controller.dispatch_prompt(&mut restored, &registry, &device, prompt, false);
        assert_eq!(refused.code, Some(ErrorCode::Unauthorized));
        capture_security(prompt, &refused);
    }
    let refused = crate::remote::command::CancelAdmissions.dispatch(
        &mut restored,
        &registry,
        &device,
        &cancel,
        None,
        || panic!("revoked retry must not cancel"),
    );
    assert_eq!(refused.code, Some(ErrorCode::Unauthorized));
    capture_security(&cancel, &refused);
    assert!(restored.worker_handles(&project).is_empty());
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    assert_eq!(cancels.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(root.join("session.jsonl")).unwrap(), journal);
    replay_controller.shutdown(&restored, Instant::now() + Duration::from_secs(2));
    let submission_wires = submissions
        .iter()
        .map(|(prompt, accepted)| {
            let mut wire = Vec::new();
            crate::remote::frame::write_frame(&mut wire, accepted).unwrap();
            json!({"request":prompt,"wire_base64":STANDARD.encode(wire)})
        })
        .collect::<Vec<_>>();
    let evidence = json!({"request":cancel,"exchanges":exchanges,"receipts":[first,second,third],"after":listed,
        "starts":starts.load(Ordering::SeqCst),"cancel_observations":cancels.load(Ordering::SeqCst),"fixture_only":true,
        "actual_agent_execution":true,"target_user_turns":1,"target_assistant_turns":0,"sibling_assistant_turns":1,"finished":finished,
        "kotlin_submissions":submission_wires,"submission_restart_equal":true,"security_exchanges":security_exchanges,
        "post_security_journal_unchanged":true,"post_security_workers_absent":true});
    std::fs::write(&result_path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    run_java("validate");
    if let Ok(path) = std::env::var("ZENPI_ANDROID_WORKER_CANCEL_OUTPUT") {
        std::fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
}

fn run_worker_cancel_kotlin(root: &std::path::Path, phase: &str) {
    let mut child =
        std::process::Command::new(std::env::var("ZENPI_ANDROID_INTEROP_JAVA").unwrap())
            .args([
                format!("-Dzenpi.workercancel.phase={phase}"),
                format!(
                    "-Dzenpi.workercancel.seed={}",
                    root.join("seed.json").display()
                ),
                format!(
                    "-Dzenpi.workercancel.command={}",
                    root.join("command.frame").display()
                ),
                format!(
                    "-Dzenpi.workercancel.results={}",
                    root.join("results.json").display()
                ),
                "-cp".into(),
                std::env::var("ZENPI_ANDROID_INTEROP_CLASSPATH").unwrap(),
                "org.junit.runner.JUnitCore".into(),
                "zenpi.AndroidRustWorkerCancelTest".into(),
            ])
            .spawn()
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "Kotlin {phase}");
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Kotlin deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn paged_worker_status_is_device_scoped_digest_fenced_and_strips_output() {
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
    let mut controller = WorktreeHost::default();
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &state.active_id,
        RuntimeConfig::default(),
        move |_, _: WorkerPrompt, _| Err(AgentError::InvalidTurn("status fixture".into())),
    )
    .unwrap();
    controller.lanes.insert(
        (project.clone(), state.active_id.clone()),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live: Arc::new(crate::remote::live_text::LivePromptText::default()),
        },
    );
    for index in 0..18 {
        let prompt = request(
            &pool,
            &format!("page-task-{index}"),
            Operation::Prompt,
            json!({"text":"private prompt", "subtab_id":state.active_id,"subtab_revision":state.revision}),
        );
        assert_eq!(
            controller
                .dispatch_prompt(&mut pool, &registry, &device, &prompt, false)
                .execution_state,
            Some(crate::remote::protocol::ExecutionState::Accepted)
        );
    }
    controller.poll(&mut pool);
    let mut first = request(
        &pool,
        "page-first",
        Operation::WorkspaceList,
        json!({"view":"worker_status","offset":0,"digest":null}),
    );
    first.required_owner = None;
    first.expected_revision = None;
    let page = controller
        .status_page(&pool, &registry, &device, &first)
        .unwrap();
    assert_eq!(
        page.execution_state,
        Some(crate::remote::protocol::ExecutionState::Succeeded)
    );
    let payload = match page.payload {
        Message::Response { result } => result,
        _ => panic!("missing status result"),
    };
    assert_eq!(payload["offset"], 0);
    assert_eq!(payload["next_offset"], 16);
    assert_eq!(payload["total_tasks"], 18);
    assert_eq!(payload["tasks"].as_array().unwrap().len(), 16);
    assert!(!payload.to_string().contains("private prompt"));
    let digest = payload["digest"].as_str().unwrap().to_owned();
    first.id = Some("page-second".into());
    if let Message::Request { arguments, .. } = &mut first.payload {
        arguments["offset"] = json!(16);
        arguments["digest"] = json!(digest);
    }
    let second = controller
        .status_page(&pool, &registry, &device, &first)
        .unwrap();
    let second_result = match second.payload {
        Message::Response { result } => result,
        _ => panic!("missing second"),
    };
    assert_eq!(second_result["offset"], 16);
    assert_eq!(second_result["next_offset"], 18);
    assert_eq!(second_result["has_more"], false);
    assert_eq!(
        controller
            .status_page(&pool, &registry, &foreign, &first)
            .unwrap()
            .code,
        Some(ErrorCode::RevisionConflict)
    );
    if let Message::Request { arguments, .. } = &mut first.payload {
        arguments["digest"] = json!("0".repeat(64));
    }
    assert_eq!(
        controller
            .status_page(&pool, &registry, &device, &first)
            .unwrap()
            .code,
        Some(ErrorCode::RevisionConflict)
    );
    let mut extra = request(
        &pool,
        "bad-page",
        Operation::WorkspaceList,
        json!({"view":"worker_status","offset":0,"digest":null,"extra":true}),
    );
    extra.required_owner = None;
    extra.expected_revision = None;
    assert_eq!(
        controller
            .status_page(&pool, &registry, &device, &extra)
            .unwrap()
            .code,
        Some(ErrorCode::InvalidRequest)
    );
    controller.shutdown(&pool, Instant::now() + Duration::from_secs(1));
}

#[test]
fn completed_task_outside_summary_remains_readable_from_later_page_without_resubmission() {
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
    let mut controller = WorktreeHost::default();
    for index in (0..18).rev() {
        let prompt = request(
            &pool,
            &format!("completed-page-{index:02}"),
            Operation::Prompt,
            json!({"text":format!("page-output-{index:02}"),"subtab_id":tabs.active_id,"subtab_revision":tabs.revision}),
        );
        let admitted = controller.dispatch_prompt(&mut pool, &registry, &device, &prompt, false);
        assert_eq!(
            admitted.execution_state,
            Some(crate::remote::protocol::ExecutionState::Accepted),
            "task {index}: {admitted:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while controller.busy(&project) {
            controller.poll(&mut pool);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let summary = controller.listing(&pool, device.id(), &project);
    assert_eq!(summary.as_array().unwrap().len(), 16);
    let mut page_request = request(
        &pool,
        "completed-first",
        Operation::WorkspaceList,
        json!({"view":"worker_status","offset":0,"digest":null}),
    );
    page_request.required_owner = None;
    page_request.expected_revision = None;
    let Message::Response { result: first } = controller
        .status_page(&pool, &registry, &device, &page_request)
        .unwrap()
        .payload
    else {
        panic!("missing first page");
    };
    page_request.id = Some("completed-second".into());
    page_request.payload = Message::Request {
        operation: Operation::WorkspaceList,
        arguments: json!({"view":"worker_status","offset":16,"digest":first["digest"]}),
    };
    let Message::Response { result: second } = controller
        .status_page(&pool, &registry, &device, &page_request)
        .unwrap()
        .payload
    else {
        panic!("missing second page");
    };
    assert_eq!(second["total_tasks"], 18);
    assert_eq!(second["tasks"].as_array().unwrap().len(), 2);
    // The summary keeps recent completions, whereas the stable pager sorts IDs.
    // Select an actual paged identity absent from the summary, not a presumed index.
    let target = second["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| {
            !summary
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["request_id"] == task["request_id"])
        })
        .expect("task outside bounded summary");
    assert_eq!(target["state"], "succeeded");
    let before_master = std::fs::read(master.lock().unwrap().session().path()).unwrap();
    let revision = pool.workspace_revision();
    let workers_before = std::fs::read_dir(root.join(".zenpi/workers"))
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            (path.clone(), std::fs::read(path).unwrap())
        })
        .collect::<BTreeMap<_, _>>();
    for history in [false, true] {
        let mut args = json!({"request_id":target["request_id"],"offset":0,"digest":null});
        if history {
            args["view"] = json!("history");
        }
        let mut read = request(
            &pool,
            "read-paged-completion",
            Operation::TranscriptRead,
            args,
        );
        read.required_owner = None;
        read.expected_revision = None;
        let result = crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap();
        assert_eq!(result["request_id"], target["request_id"]);
        assert_eq!(result["subtab_id"], target["subtab_id"]);
        assert!(result.to_string().contains("page-output-"));
        assert_eq!(
            crate::remote::transcript::read(&pool, &registry, &foreign, &read),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(
            crate::remote::transcript::read(&pool, &registry, &device, &read).unwrap(),
            result
        );
    }
    assert_eq!(pool.workspace_revision(), revision);
    assert_eq!(
        std::fs::read(master.lock().unwrap().session().path()).unwrap(),
        before_master
    );
    for (path, bytes) in workers_before {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    assert!(pool.worker_handles(&project).is_empty());
    assert!(!controller.busy(&project));
    controller.shutdown(&pool, Instant::now() + Duration::from_secs(1));
}

#[test]
fn sibling_live_lanes_keep_executing_and_refresh_only_unchanged_scope_after_quota_commit() {
    use crate::remote::protocol::ExecutionState;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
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
        state
            .add_directory(&project, &root, &child, "child")
            .unwrap(),
    )
    .unwrap();
    let state = pool.subtab_state(&project).unwrap();
    let tabs = [state.tabs[0].id.clone(), state.tabs[1].id.clone()];
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let other_device = phone(&registry, &project);
    let release = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut controller = WorktreeHost::default();
    for tab in &tabs {
        let gates = release.clone();
        let starts = entered.clone();
        let runner = Runner::spawn(
            &mut pool,
            &project,
            tab,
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
        controller.lanes.insert(
            (project.clone(), tab.clone()),
            Lane {
                runner,
                progress: WorkerProgress::default(),
                live: Arc::new(crate::remote::live_text::LivePromptText::default()),
            },
        );
    }
    for (index, tab) in tabs.iter().enumerate() {
        let req = request(
            &pool,
            &format!("original-{index}"),
            Operation::Prompt,
            json!({"text":format!("original-{index}"),"subtab_id":tab,"subtab_revision":state.revision}),
        );
        assert_eq!(
            controller
                .dispatch_prompt(&mut pool, &registry, &device, &req, false)
                .execution_state,
            Some(ExecutionState::Accepted)
        );
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while entered.load(Ordering::Acquire) != 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    // Both roots have active writers; changing one quota must not take the other's Agent lock.
    for (index, tab) in tabs.iter().enumerate() {
        let current = pool.subtab_state(&project).unwrap();
        let quota = request(
            &pool,
            &format!("quota-{index}"),
            Operation::SetConcurrency,
            json!({"subtab_id":tab,"subtab_revision":current.revision,"concurrency":2}),
        );
        if index == 0 {
            assert_eq!(
                controller
                    .dispatch_quota(&mut pool, &registry, &device, &quota, false)
                    .unwrap()
                    .execution_state,
                Some(ExecutionState::UnknownOutcome)
            );
            let competing = request(
                &pool,
                "competing-sibling-quota",
                Operation::SetConcurrency,
                json!({"subtab_id":tabs[1],"subtab_revision":current.revision,"concurrency":2}),
            );
            let checkpoint = std::fs::read(root.join("project-workspace.json")).unwrap();
            let owners = pool.worker_handles(&project).len();
            assert_eq!(
                controller
                    .dispatch_quota(&mut pool, &registry, &other_device, &competing, false)
                    .unwrap()
                    .code,
                Some(ErrorCode::Busy)
            );
            assert_eq!(
                super::super::subtab::mutate(&mut pool, &registry, &other_device, &competing),
                Err(ErrorCode::Busy)
            );
            assert_eq!(pool.unresolved_quota_intents().len(), 1);
            assert_eq!(pool.worker_handles(&project).len(), owners);
            assert_eq!(
                std::fs::read(root.join("project-workspace.json")).unwrap(),
                checkpoint
            );
            assert_eq!(
                controller.lanes[&(project.clone(), tabs[1].clone())]
                    .runner
                    .quota(),
                1
            );
            assert!(
                !controller.lanes[&(project.clone(), tabs[1].clone())]
                    .runner
                    .quota_change_pending()
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let value = controller
                .dispatch_quota(&mut pool, &registry, &device, &quota, false)
                .unwrap();
            if value.execution_state == Some(ExecutionState::Succeeded) {
                break;
            }
            assert_eq!(value.execution_state, Some(ExecutionState::UnknownOutcome));
            controller.poll(&mut pool);
            assert!(Instant::now() < deadline, "{value:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
        let current = pool.subtab_state(&project).unwrap();
        let sibling = &tabs[1 - index];
        let prompt = request(
            &pool,
            &format!("fresh-sibling-{index}"),
            Operation::Prompt,
            json!({"text":format!("fresh-sibling-{index}"),"subtab_id":sibling,"subtab_revision":current.revision}),
        );
        assert_eq!(
            controller
                .dispatch_prompt(&mut pool, &registry, &device, &prompt, false)
                .execution_state,
            Some(ExecutionState::Accepted)
        );
        assert_eq!(
            controller.lanes[&(project.clone(), sibling.clone())]
                .runner
                .scope()
                .3,
            current.revision
        );
    }
    assert_eq!(
        pool.subtab_state(&project)
            .unwrap()
            .tabs
            .iter()
            .map(|tab| tab.concurrency)
            .collect::<Vec<_>>(),
        vec![2, 2]
    );
    assert_eq!(pool.worker_handles(&project).len(), 4);
    release.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(3);
    while controller.busy(&project) {
        controller.poll(&mut pool);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(entered.load(Ordering::Acquire), 4);
    assert!(pool.worker_handles(&project).is_empty());
    let values = controller.listing(&pool, device.id(), &project);
    assert_eq!(
        values
            .as_array()
            .unwrap()
            .iter()
            .filter(|value| value["state"] == "succeeded")
            .count(),
        4
    );
    assert!(master.lock().unwrap().session().turns().is_empty());
}

#[test]
fn production_worker_prompt_pipeline_emits_redacted_text_and_retains_completed_result() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master.clone()).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let state = pool.subtab_state(&project).unwrap();
    let live = Arc::new(crate::remote::live_text::LivePromptText::default());
    let runner = Runner::spawn_observed_prompts(
        &mut pool,
        &project,
        &state.active_id,
        RuntimeConfig::default(),
        live.clone(),
    )
    .unwrap();
    let req = request(
        &pool,
        "actual-stream",
        Operation::Prompt,
        json!({"text":"public\nAPI_KEY=PRIVATE_ACTUAL_STREAM\n", "subtab_id":state.active_id,"subtab_revision":state.revision}),
    );
    runner
        .try_submit(WorkerPrompt {
            text: "public\nAPI_KEY=PRIVATE_ACTUAL_STREAM\n".into(),
            request: req.clone(),
            device: "device".into(),
        })
        .unwrap();
    loop {
        if let crate::runtime::RuntimeEvent::Completed { outcome, .. } =
            runner.recv_timeout(Duration::from_secs(3)).unwrap()
        {
            assert!(matches!(outcome, crate::runtime::JobOutcome::Succeeded(_)));
            break;
        }
    }
    let text = live
        .snapshot(
            "device",
            &project,
            &pool.active_context().session_id,
            "actual-stream",
        )
        .unwrap()
        .text;
    assert!(text.contains("public"));
    assert!(!text.contains("PRIVATE_ACTUAL_STREAM"));
    assert!(
        live.snapshot(
            "foreign",
            &project,
            &pool.active_context().session_id,
            "actual-stream"
        )
        .is_none()
    );
    assert!(master.lock().unwrap().session().turns().is_empty());
    runner.shutdown_and_join().unwrap();
}

#[test]
fn concurrent_live_worker_text_is_request_device_scoped_and_removed_at_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let initial = pool.subtab_state(&project).unwrap();
    pool.commit_subtabs(
        &project,
        initial.revision,
        initial.set_concurrency(&initial.active_id, 2).unwrap(),
    )
    .unwrap();
    let state = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let other = phone(&registry, &project);
    let live = Arc::new(crate::remote::live_text::LivePromptText::default());
    let emitting = live.clone();
    let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let started = entered.clone();
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &state.active_id,
        RuntimeConfig::default(),
        move |_, job: WorkerPrompt, token| {
            emitting.update(
                &job.request,
                &job.device,
                &crate::backend::ProviderEvent::TextDelta {
                    delta: format!("{}\nAPI_KEY=PRIVATE", job.text),
                },
            );
            emitting.update(
                &job.request,
                &job.device,
                &crate::backend::ProviderEvent::TextDelta {
                    delta: "_WORKER_STREAM_SECRET\n".into(),
                },
            );
            started.fetch_add(1, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !token.is_cancelled() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(AgentError::InvalidTurn("PRIVATE_DIAGNOSTIC".into()))
        },
    )
    .unwrap();
    let mut controller = WorktreeHost::default();
    controller.lanes.insert(
        (project.clone(), state.active_id.clone()),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live: live.clone(),
        },
    );
    let requests: Vec<_> = (0..2).map(|index| request(&pool, &format!("live-{index}"), Operation::Prompt,
        json!({"text":format!("worker-{index}"), "subtab_id":state.active_id,"subtab_revision":state.revision}))).collect();
    for (device, request) in [(&device, &requests[0]), (&other, &requests[1])] {
        assert_eq!(
            controller
                .dispatch_prompt(&mut pool, &registry, device, request, false)
                .execution_state,
            Some(crate::remote::protocol::ExecutionState::Accepted)
        );
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while entered.load(Ordering::Acquire) != 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    controller.poll(&mut pool);
    for (device, index) in [(&device, 0), (&other, 1)] {
        let values = controller.listing(&pool, device.id(), &project);
        assert_eq!(values.as_array().unwrap().len(), 1);
        let text = values[0]["stream_text"].as_str().unwrap();
        assert!(text.contains(&format!("worker-{index}")));
        assert!(!text.contains(&format!("worker-{}", 1 - index)));
        assert!(!text.contains("PRIVATE_WORKER_STREAM_SECRET"));
        assert!(
            super::super::worker_progress::listing(&pool, device.id(), &project)[0]
                .get("stream_text")
                .is_none()
        );
    }
    let cancel = request(
        &pool,
        "cancel-live-0",
        Operation::Cancel,
        json!({"request_id":"live-0"}),
    );
    controller
        .cancel(&mut pool, &registry, &device, &cancel)
        .unwrap();
    loop {
        controller.poll(&mut pool);
        let values = controller.listing(&pool, device.id(), &project);
        if values[0]["state"] == "cancelled" {
            assert!(values[0].get("stream_text").is_none());
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        live.snapshot(
            device.id(),
            &project,
            &pool.active_context().session_id,
            "live-0"
        )
        .is_none()
    );
    assert!(
        controller.listing(&pool, other.id(), &project)[0]["stream_text"]
            .as_str()
            .unwrap()
            .contains("worker-1")
    );
    controller.shutdown(&pool, Instant::now() + Duration::from_secs(1));
}

#[test]
fn controller_routes_one_queued_cancel_and_shutdown_records_other_job_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let master = Arc::new(Mutex::new(Agent::with_echo(
        SessionStore::open_in_workspace(root.join("session.jsonl"), &root).unwrap(),
    )));
    let mut pool = ProjectOwnerPool::new(master).unwrap();
    pool.restore_checkpoint().unwrap();
    let project = pool.active_context().project_id.clone();
    let state = pool.subtab_state(&project).unwrap();
    let registry = DeviceRegistry::new(root.join("devices.json"), "a".repeat(64)).unwrap();
    let device = phone(&registry, &project);
    let other = phone(&registry, &project);
    let entered = Arc::new(AtomicBool::new(false));
    let started = entered.clone();
    let runner = Runner::spawn(
        &mut pool,
        &project,
        &state.active_id,
        RuntimeConfig::default(),
        move |_, _: WorkerPrompt, token| {
            started.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !token.is_cancelled() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(AgentError::InvalidTurn(
                "PRIVATE_EXECUTION_DIAGNOSTIC".into(),
            ))
        },
    )
    .unwrap();
    let mut controller = WorktreeHost::default();
    controller.lanes.insert(
        (project.clone(), state.active_id.clone()),
        Lane {
            runner,
            progress: WorkerProgress::default(),
            live: Arc::new(crate::remote::live_text::LivePromptText::default()),
        },
    );
    for index in 0..2 {
        let req = request(
            &pool,
            &format!("job-{index}"),
            Operation::Prompt,
            json!({"text":"wait", "subtab_id":state.active_id, "subtab_revision":state.revision}),
        );
        assert_eq!(
            controller
                .dispatch_prompt(&mut pool, &registry, &device, &req, false)
                .execution_state,
            Some(crate::remote::protocol::ExecutionState::Accepted)
        );
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while !entered.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let cancel = request(
        &pool,
        "cancel-job-1",
        Operation::Cancel,
        json!({"request_id":"job-1"}),
    );
    assert_eq!(
        controller
            .cancel(&mut pool, &registry, &other, &cancel)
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
    loop {
        controller.poll(&mut pool);
        let values = controller.listing(&pool, device.id(), &project);
        if values
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["request_id"] == "job-1" && value["state"] == "cancelled")
        {
            break;
        }
        assert!(Instant::now() < deadline, "{values}");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(controller.busy(&project));
    controller.shutdown(&pool, Instant::now() + Duration::from_secs(1));
    let values = super::super::worker_progress::listing(&pool, device.id(), &project);
    assert!(
        values
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["request_id"] == "job-0" && value["state"] == "unknown_outcome")
    );
    assert!(!values.to_string().contains("PRIVATE_EXECUTION_DIAGNOSTIC"));
}
