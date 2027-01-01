//! Lazy 4 MiB async event mailbox, host wakeup condvar, and JSONL event/response writers.

use std::{
    collections::{HashMap, VecDeque},
    io::{self, Write},
    sync::{Arc, Condvar, Mutex, mpsc},
    time::Duration,
};

use serde_json::json;

use super::async_loop::{ReaderMessage, write_runtime_rejection};
use super::replay::ReplayState;
use super::{
    HeadlessError, MAX_ASYNC_AGENT_BYTES, MAX_ASYNC_AGENT_EVENTS, MAX_ASYNC_PROVIDER_BYTES,
    MAX_ASYNC_PROVIDER_EVENTS, MAX_PENDING_STEERS,
};
use crate::{
    backend::ProviderEvent,
    core::{Agent, AgentError, AgentEvent, ProcessResult, TurnInputRequest},
    project_workspace::ProjectContext,
    protocol::{StdioEvent, StdioResponse, encode_line},
};

pub(super) struct AsyncWork {
    pub(super) project: ProjectContext,
    pub(super) id: Option<String>,
    pub(super) command: &'static str,
    pub(super) version: u16,
    pub(super) events: Arc<Mutex<AsyncEventBuffer>>,
    pub(super) turn_id: Arc<Mutex<Option<String>>>,
}

/// Runtime result shared by normal provider turns and explicit local shell
/// operations. Shell output is kept as JSON so the headless wire can expose
/// the complete supervised outcome without manufacturing a provider turn.
pub(super) enum AsyncProcessResult {
    NewSession(crate::project_workspace::NewSessionCommit),
    Turn(ProcessResult),
    UserShell(serde_json::Value),
    ResourceControl(serde_json::Value),
}

/// Events produced by one background request are kept with that request.
/// The runtime may start a queued replacement before the host has consumed
/// the previous `Completed` event; storing only a global `Agent` event vector
/// would then correlate the replacement's lifecycle to the wrong request.
pub(super) struct BufferedEvent<T> {
    pub(super) event: T,
    pub(super) serialized_bytes: usize,
    /// Position in the request's single production order. Provider deltas
    /// and agent/tool lifecycle events keep separate byte budgets, but are
    /// merged by this value so the wire shows them in causal order.
    pub(super) order: u64,
}

/// One entry of a request mailbox, in the order the worker produced it.
pub(super) enum MailboxEvent {
    Provider(ProviderEvent),
    Agent(AgentEvent),
}

/// Everything detached from a request mailbox by one drain.
pub(super) struct MailboxDrain {
    pub(super) events: Vec<MailboxEvent>,
    pub(super) provider_dropped: DroppedEvents,
    pub(super) agent_dropped: DroppedEvents,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct DroppedEvents {
    pub(super) count: u64,
    pub(super) bytes: u64,
}

impl DroppedEvents {
    pub(super) fn record(&mut self, bytes: usize) {
        self.count = self.count.saturating_add(1);
        self.bytes = self
            .bytes
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
    }

    pub(super) fn is_empty(self) -> bool {
        self.count == 0
    }
}

/// ZE-300: the async host sleeps until a producer bumps this generation
/// (stdin line, runtime event, provider/agent event, approval, input reply)
/// instead of waking every 10 ms. Shared by every host in the process;
/// a wake meant for another host is only a spurious, harmless loop turn.
struct HostWake {
    generation: Mutex<u64>,
    changed: Condvar,
}

static HOST_WAKE: HostWake = HostWake {
    generation: Mutex::new(0),
    changed: Condvar::new(),
};

/// Longest idle sleep: the owner heartbeat and signal checks still run.
const HOST_IDLE_WAIT: Duration = Duration::from_secs(1);

pub(super) fn wake_host() {
    let mut generation = HOST_WAKE
        .generation
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *generation = generation.wrapping_add(1);
    HOST_WAKE.changed.notify_all();
}

pub(super) fn host_generation() -> u64 {
    *HOST_WAKE
        .generation
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Sleep until the generation moves past `seen` or `timeout` elapses.
pub(super) fn wait_host(seen: u64, timeout: Duration) {
    let generation = HOST_WAKE
        .generation
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let _ = HOST_WAKE
        .changed
        .wait_timeout_while(generation, timeout, |current| *current == seen);
}

/// Take the next reader message, sleeping on the host wake when idle.
pub(super) fn next_reader_message(
    line_rx: &mpsc::Receiver<ReaderMessage>,
    seen: u64,
) -> Result<ReaderMessage, mpsc::RecvTimeoutError> {
    match line_rx.try_recv() {
        Ok(message) => return Ok(message),
        Err(mpsc::TryRecvError::Disconnected) => return Err(mpsc::RecvTimeoutError::Disconnected),
        Err(mpsc::TryRecvError::Empty) => {}
    }
    wait_host(seen, HOST_IDLE_WAIT);
    line_rx.try_recv().map_err(|error| match error {
        mpsc::TryRecvError::Empty => mpsc::RecvTimeoutError::Timeout,
        mpsc::TryRecvError::Disconnected => mpsc::RecvTimeoutError::Disconnected,
    })
}

#[derive(Default)]
pub(super) struct AsyncEventBuffer {
    pub(super) provider: Vec<BufferedEvent<ProviderEvent>>,
    pub(super) agent: Vec<BufferedEvent<AgentEvent>>,
    pub(super) provider_bytes: usize,
    pub(super) agent_bytes: usize,
    pub(super) provider_dropped: DroppedEvents,
    pub(super) agent_dropped: DroppedEvents,
    pub(super) next_order: u64,
}

const EVENT_MAILBOX_POISONED: &str = "headless event mailbox mutex poisoned";

pub(super) fn event_mailbox_headless_error() -> HeadlessError {
    HeadlessError::Io(io::Error::other(EVENT_MAILBOX_POISONED))
}

pub(super) fn event_mailbox_agent_error() -> AgentError {
    AgentError::InvalidTurn(EVENT_MAILBOX_POISONED.into())
}

pub(super) fn event_mailbox_backend_error() -> crate::backend::BackendError {
    crate::backend::BackendError::Transport(EVENT_MAILBOX_POISONED.into())
}

fn serialized_event_len<T: serde::Serialize>(event: &T) -> usize {
    #[derive(Default)]
    struct ByteCounter(usize);

    impl Write for ByteCounter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut counter = ByteCounter::default();
    // These two event enums and every nested value use derived serializers
    // that cannot fail with the counting writer. Treat an unexpected error as
    // an over-limit event rather than retaining an unaccounted value.
    serde_json::to_writer(&mut counter, event).map_or(usize::MAX, |()| counter.0)
}

fn is_admission_event(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::TurnAccepted { .. } | AgentEvent::TurnRejected { .. }
    )
}

fn is_priority_agent_event(event: &AgentEvent) -> bool {
    is_admission_event(event)
        || matches!(
            event,
            AgentEvent::ToolCall { .. } | AgentEvent::ToolResult { .. }
        )
}

impl AsyncEventBuffer {
    pub(super) fn next_order(&mut self) -> u64 {
        let order = self.next_order;
        self.next_order = self.next_order.saturating_add(1);
        order
    }

    pub(super) fn push_provider(&mut self, event: ProviderEvent) {
        self.push_provider_inner(event);
        wake_host();
    }

    pub(super) fn push_agent(&mut self, event: AgentEvent) {
        self.push_agent_inner(event);
        wake_host();
    }

    pub(super) fn push_provider_inner(&mut self, event: ProviderEvent) {
        let order = self.next_order();
        let serialized_bytes = serialized_event_len(&event);
        let next_bytes = self.provider_bytes.checked_add(serialized_bytes);
        if self.provider.len() < MAX_ASYNC_PROVIDER_EVENTS
            && next_bytes.is_some_and(|bytes| bytes <= MAX_ASYNC_PROVIDER_BYTES)
        {
            self.provider_bytes = next_bytes.unwrap_or(self.provider_bytes);
            self.provider.push(BufferedEvent {
                event,
                serialized_bytes,
                order,
            });
        } else {
            self.provider_dropped.record(serialized_bytes);
        }
    }

    pub(super) fn push_agent_inner(&mut self, event: AgentEvent) {
        let order = self.next_order();
        let serialized_bytes = serialized_event_len(&event);
        if is_priority_agent_event(&event) {
            // Admission and tool lifecycle boundaries take priority over
            // replaceable progress. A slow consumer must not leave a tool
            // visibly running after its terminal event was discarded.
            // Admission is a correctness boundary, not best-effort progress.
            // If a flood has consumed the mailbox, evict ordinary lifecycle
            // events until this small, bounded marker fits. Never evict an
            // earlier TurnAccepted/TurnRejected marker.
            if serialized_bytes > MAX_ASYNC_AGENT_BYTES {
                self.agent_dropped.record(serialized_bytes);
                return;
            }
            loop {
                let fits_count = self.agent.len() < MAX_ASYNC_AGENT_EVENTS;
                let fits_bytes = self
                    .agent_bytes
                    .checked_add(serialized_bytes)
                    .is_some_and(|bytes| bytes <= MAX_ASYNC_AGENT_BYTES);
                if fits_count && fits_bytes {
                    self.agent_bytes = self
                        .agent_bytes
                        .checked_add(serialized_bytes)
                        .unwrap_or(self.agent_bytes);
                    self.agent.push(BufferedEvent {
                        event,
                        serialized_bytes,
                        order,
                    });
                    return;
                }

                let Some(eviction_index) = self.agent.iter().position(|buffered| {
                    if is_admission_event(&event) {
                        !is_admission_event(&buffered.event)
                    } else {
                        !is_priority_agent_event(&buffered.event)
                    }
                }) else {
                    // Valid core admission markers are tiny and bounded. This
                    // branch is only reachable after a pathological sequence
                    // of markers; report the loss rather than violating the
                    // byte/count bound.
                    self.agent_dropped.record(serialized_bytes);
                    return;
                };
                let evicted = self.agent.remove(eviction_index);
                self.agent_bytes = self.agent_bytes.saturating_sub(evicted.serialized_bytes);
                self.agent_dropped.record(evicted.serialized_bytes);
            }
        }

        let next_bytes = self.agent_bytes.checked_add(serialized_bytes);
        if self.agent.len() < MAX_ASYNC_AGENT_EVENTS
            && next_bytes.is_some_and(|bytes| bytes <= MAX_ASYNC_AGENT_BYTES)
        {
            self.agent_bytes = next_bytes.unwrap_or(self.agent_bytes);
            self.agent.push(BufferedEvent {
                event,
                serialized_bytes,
                order,
            });
        } else {
            self.agent_dropped.record(serialized_bytes);
        }
    }

    /// Detach every buffered event as one causally ordered sequence. Both
    /// queues are already sorted by production order (pushes append and
    /// eviction only removes), so a linear merge restores the interleaving
    /// in which the worker produced provider deltas and tool lifecycle.
    pub(super) fn take_ordered(&mut self) -> MailboxDrain {
        let provider = std::mem::take(&mut self.provider);
        let agent = std::mem::take(&mut self.agent);
        self.provider.shrink_to(0);
        self.agent.shrink_to(0);
        self.provider_bytes = 0;
        self.agent_bytes = 0;
        let mut events = Vec::with_capacity(provider.len().saturating_add(agent.len()));
        let mut provider = provider.into_iter().peekable();
        let mut agent = agent.into_iter().peekable();
        loop {
            let take_provider = match (provider.peek(), agent.peek()) {
                (Some(next_provider), Some(next_agent)) => next_provider.order < next_agent.order,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_provider {
                if let Some(buffered) = provider.next() {
                    events.push(MailboxEvent::Provider(buffered.event));
                }
            } else if let Some(buffered) = agent.next() {
                events.push(MailboxEvent::Agent(buffered.event));
            }
        }
        MailboxDrain {
            events,
            provider_dropped: std::mem::take(&mut self.provider_dropped),
            agent_dropped: std::mem::take(&mut self.agent_dropped),
        }
    }
}

/// A steer received while the active worker is still between runtime
/// admission and `Agent::submit`.  The runtime emits `Started` as soon as it
/// launches a job, but the agent turn ID is only known after the job acquires
/// the session lock.  Keeping the request here avoids converting that small
/// race window into a spurious `no_active_turn` response.
pub(super) struct PendingSteer {
    pub(super) owner: Arc<Mutex<Agent>>,
    pub(super) project: ProjectContext,
    pub(super) id: Option<String>,
    /// Wire command that admitted the steer (`steer`, or a `prompt` sent
    /// with `mode: "steer"`), echoed on every response for this request.
    pub(super) command: &'static str,
    pub(super) version: u16,
    pub(super) text: String,
    pub(super) expected_turn_id: Option<String>,
    pub(super) target_job: crate::runtime::JobId,
    pub(super) cancel_sent: bool,
    pub(super) superseded_turn_id: Option<String>,
}

pub(super) fn enqueue_pending_steer<W: Write>(
    pending_steers: &mut VecDeque<PendingSteer>,
    pending: PendingSteer,
    output: &mut W,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    if pending_steers.len() >= MAX_PENDING_STEERS {
        // This is a host-side admission failure, not a worker failure.  Keep
        // the JSONL session alive and let the caller retry with backpressure.
        write_runtime_rejection(
            output,
            pending.id,
            "steer",
            crate::runtime::SubmitError::QueueFull,
            pending.version,
            replay,
        )?;
    } else {
        pending_steers.push_back(pending);
    }
    Ok(())
}

// One value per admitted request, moved straight into the runner.
#[allow(clippy::large_enum_variant)]
pub(super) enum AsyncTurn {
    NewSession(crate::project_workspace::NewSessionPlan),
    ToolOutput(crate::protocol::OutputRequest),
    Tree(crate::protocol::TreeRequest),
    ResourceControl(String),
    Standard(TurnInputRequest),
    UserShell(String),
    Reissue {
        message: String,
        superseded_turn_id: String,
    },
}

pub(super) struct AsyncRequest {
    pub(super) owner: Option<Arc<Mutex<Agent>>>,
    pub(super) expected_session: Option<String>,
    pub(super) turn: AsyncTurn,
    pub(super) events: Arc<Mutex<AsyncEventBuffer>>,
    pub(super) started_turn_id: Arc<Mutex<Option<String>>>,
}

pub(super) type ProviderEventQueue = Arc<Mutex<AsyncEventBuffer>>;
pub(super) type StartedTurn = Arc<Mutex<Option<String>>>;
pub(super) type AsyncRequestParts = (AsyncRequest, ProviderEventQueue, StartedTurn);

impl AsyncRequest {
    pub(super) fn with_owner(
        mut self,
        owner: &Arc<Mutex<Agent>>,
        project: &ProjectContext,
    ) -> Self {
        self.expected_session = Some(project.session_id.clone());
        self.owner = Some(Arc::clone(owner));
        self
    }

    pub(super) fn new(request: TurnInputRequest) -> AsyncRequestParts {
        let events = Arc::new(Mutex::new(AsyncEventBuffer::default()));
        let started_turn_id = Arc::new(Mutex::new(None));
        (
            Self {
                owner: None,
                expected_session: None,
                turn: AsyncTurn::Standard(request),
                events: Arc::clone(&events),
                started_turn_id: Arc::clone(&started_turn_id),
            },
            events,
            started_turn_id,
        )
    }

    pub(super) fn reissue(message: String, superseded_turn_id: String) -> AsyncRequestParts {
        let events = Arc::new(Mutex::new(AsyncEventBuffer::default()));
        let started_turn_id = Arc::new(Mutex::new(None));
        (
            Self {
                owner: None,
                expected_session: None,
                turn: AsyncTurn::Reissue {
                    message,
                    superseded_turn_id,
                },
                events: Arc::clone(&events),
                started_turn_id: Arc::clone(&started_turn_id),
            },
            events,
            started_turn_id,
        )
    }

    pub(super) fn tool_output(request: crate::protocol::OutputRequest) -> AsyncRequestParts {
        let (mut job, events, started) = Self::new(TurnInputRequest::new(""));
        job.turn = AsyncTurn::ToolOutput(request);
        (job, events, started)
    }
    pub(super) fn tree(request: crate::protocol::TreeRequest) -> AsyncRequestParts {
        let (mut job, events, started) = Self::new(TurnInputRequest::new(""));
        job.turn = AsyncTurn::Tree(request);
        (job, events, started)
    }

    pub(super) fn resource_control(input: String) -> AsyncRequestParts {
        let (mut request, events, started) = Self::new(TurnInputRequest::new(""));
        request.turn = AsyncTurn::ResourceControl(input);
        (request, events, started)
    }

    pub(super) fn user_shell(input: String) -> AsyncRequestParts {
        let events = Arc::new(Mutex::new(AsyncEventBuffer::default()));
        let started_turn_id = Arc::new(Mutex::new(None));
        (
            Self {
                owner: None,
                expected_session: None,
                turn: AsyncTurn::UserShell(input),
                events: Arc::clone(&events),
                started_turn_id: Arc::clone(&started_turn_id),
            },
            events,
            started_turn_id,
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum EventMailboxStream {
    Provider,
    Agent,
}

impl EventMailboxStream {
    const fn name(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Agent => "agent",
        }
    }

    const fn max_events(self) -> usize {
        match self {
            Self::Provider => MAX_ASYNC_PROVIDER_EVENTS,
            Self::Agent => MAX_ASYNC_AGENT_EVENTS,
        }
    }

    const fn max_bytes(self) -> usize {
        match self {
            Self::Provider => MAX_ASYNC_PROVIDER_BYTES,
            Self::Agent => MAX_ASYNC_AGENT_BYTES,
        }
    }
}

fn write_dropped_event<W: Write>(
    output: &mut W,
    sequence: &mut u64,
    replay: &mut ReplayState,
    request_id: Option<String>,
    turn_id: Option<String>,
    stream: EventMailboxStream,
    dropped: DroppedEvents,
) -> Result<(), HeadlessError> {
    if dropped.is_empty() {
        return Ok(());
    }
    let value = serde_json::json!({
        "type": "event_dropped",
        "stream": stream.name(),
        "count": dropped.count,
        "bytes": dropped.bytes,
        "truncated": true,
        "limit_events": stream.max_events(),
        "limit_bytes": stream.max_bytes(),
    });
    let mut envelope = StdioEvent::new(*sequence, request_id, turn_id, value);
    envelope.project = replay.emission_project.clone();
    let current = *sequence;
    *sequence = sequence.saturating_add(1);
    let line = encode_line(&envelope)?;
    replay.remember_event(current, line.clone())?;
    output.write_all(line.as_bytes())?;
    Ok(())
}

pub(super) fn drain_provider_events<W: Write>(
    jobs: &mut HashMap<crate::runtime::JobId, AsyncWork>,
    output: &mut W,
    sequence: &mut u64,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    // Runtime job IDs are allocated in admission order; iterate them in that
    // order rather than in HashMap order so concurrent requests interleave
    // deterministically on the wire.
    let mut ordered: Vec<_> = jobs.iter().collect();
    ordered.sort_unstable_by_key(|(job_id, _)| job_id.get());
    for (_, work) in ordered {
        drain_job_mailbox(work, output, sequence, replay)?;
    }
    output.flush()?;
    Ok(())
}

pub(super) fn drain_approval_events<W: Write>(
    approval: Option<&crate::approval::ApprovalCoordinator>,
    jobs: &HashMap<crate::runtime::JobId, AsyncWork>,
    output: &mut W,
    sequence: &mut u64,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    let Some(approval) = approval else {
        return Ok(());
    };
    for request in approval.drain_pending() {
        // ApprovalRequest carries the durable turn ID. Match it to the
        // corresponding AsyncWork rather than relying on HashMap iteration;
        // queued requests may coexist with the active tool turn.
        let mut request_id = None;
        for work in jobs.values().filter(|work| {
            replay
                .emission_project
                .as_ref()
                .is_some_and(|project| work.project.project_id == project.project_id)
        }) {
            let work_turn_id = work
                .turn_id
                .lock()
                .map_err(|_| event_mailbox_headless_error())?;
            if work_turn_id.as_deref() == Some(request.turn_id.as_str()) {
                request_id = work.id.clone();
                break;
            }
        }
        let turn_id = Some(request.turn_id.clone());
        let arguments = serde_json::to_string(&request.arguments)?;
        let block = crate::view_model::ViewBlock::Approval {
            approval_id: request.request_id.clone(),
            tool: request.tool.clone(),
            arguments: arguments
                .chars()
                .take(crate::view_model::MAX_VIEW_TEXT_BYTES / 4)
                .collect(),
            state: crate::view_model::ApprovalState::Pending,
        };
        let value = serde_json::json!({
            "type": "approval_request",
            "approval": request,
            "block": block,
        });
        let current = *sequence;
        let view = crate::view_model::ViewEvent::with_context(
            current,
            request_id.clone(),
            turn_id.clone(),
            None,
            crate::view_model::ViewEventKind::ApprovalRequired {
                approval_id: request.request_id.clone(),
                tool: request.tool.clone(),
                arguments: arguments.clone(),
            },
        )?;
        let mut value = value;
        value
            .as_object_mut()
            .expect("approval event is an object")
            .insert("view".into(), serde_json::to_value(view)?);
        let mut envelope = StdioEvent::new(current, request_id, turn_id, value);
        envelope.project = replay.emission_project.clone();
        *sequence = sequence.saturating_add(1);
        let line = encode_line(&envelope)?;
        replay.remember_event(current, line.clone())?;
        output.write_all(line.as_bytes())?;
    }
    output.flush()?;
    Ok(())
}

/// Write one request's mailbox in production order. `ProviderEvent`
/// deliberately contains no turn ID; correlation is carried by the request
/// metadata captured when the submission was accepted.
pub(super) fn drain_job_mailbox<W: Write>(
    work: &AsyncWork,
    output: &mut W,
    sequence: &mut u64,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    replay.emission_project = Some(work.project.clone());
    // Detach all buffered data before serializing or writing. Holding this
    // mutex across client I/O would let a slow consumer stall the worker.
    // Read the turn correlation under the publication lock: reading it first
    // could capture None and then drain events of a just-admitted turn.
    let (work_turn_id, drained) = match work.events.lock() {
        Ok(mut events) => {
            let turn_id = work
                .turn_id
                .lock()
                .map_err(|_| event_mailbox_headless_error())?
                .clone();
            (turn_id, events.take_ordered())
        }
        Err(_) => return Err(event_mailbox_headless_error()),
    };
    for event in drained.events {
        match event {
            MailboxEvent::Agent(event) => {
                write_agent_event_line(output, sequence, work.id.clone(), &event, Some(replay))?;
            }
            MailboxEvent::Provider(event) => write_provider_event_line(
                output,
                sequence,
                replay,
                work.id.clone(),
                work_turn_id.clone(),
                &event,
            )?,
        }
    }
    write_dropped_event(
        output,
        sequence,
        replay,
        work.id.clone(),
        work_turn_id.clone(),
        EventMailboxStream::Agent,
        drained.agent_dropped,
    )?;
    write_dropped_event(
        output,
        sequence,
        replay,
        work.id.clone(),
        work_turn_id,
        EventMailboxStream::Provider,
        drained.provider_dropped,
    )?;
    Ok(())
}

fn write_provider_event_line<W: Write>(
    output: &mut W,
    sequence: &mut u64,
    replay: &mut ReplayState,
    request_id: Option<String>,
    turn_id: Option<String>,
    event: &ProviderEvent,
) -> Result<(), HeadlessError> {
    if replay.event_format == super::slim::EventFormat::Slim {
        let slim_parts: Option<(&'static str, &str, Option<&str>)> = match event {
            ProviderEvent::TextDelta { delta } => Some(("text_delta", delta.as_str(), None)),
            ProviderEvent::ReasoningDelta { delta } => {
                Some(("reasoning_delta", delta.as_str(), None))
            }
            ProviderEvent::ToolCallDelta {
                call_id,
                arguments_delta,
                ..
            } => Some((
                "tool_call_delta",
                arguments_delta.as_str(),
                call_id.as_deref(),
            )),
            _ => None,
        };
        if let Some((kind, delta, call_id)) = slim_parts {
            let current = *sequence;
            *sequence = sequence.saturating_add(1);
            // Zero-DOM fast path: skip WAL writes for droppable slim deltas.
            super::slim::write_slim_delta(
                output,
                current,
                None,
                turn_id.as_deref(),
                kind,
                delta,
                call_id,
            )?;
            return Ok(());
        }
    }
    let mut value = serde_json::to_value(event)?;
    if let Some(block) = provider_event_block(event)
        && let Some(object) = value.as_object_mut()
    {
        object.insert("block".into(), block);
    }
    let current = *sequence;
    let view = match crate::view_model::ViewEvent::from_provider_event(
        current,
        request_id.clone(),
        turn_id.as_deref(),
        None,
        event,
    ) {
        Ok(view) => ("view", serde_json::to_value(view)?),
        Err(error) => (
            "view_error",
            json!({"code":"view_model_error","message": error.to_string()}),
        ),
    };
    if let Some(object) = value.as_object_mut() {
        object.insert(view.0.into(), view.1);
    }
    let mut envelope = StdioEvent::new(current, request_id, turn_id, value);
    envelope.project = replay.emission_project.clone();
    *sequence = sequence.saturating_add(1);
    let line = encode_line(&envelope)?;
    replay.remember_event(current, line.clone())?;
    output.write_all(line.as_bytes())?;
    Ok(())
}

fn provider_event_block(event: &crate::backend::ProviderEvent) -> Option<serde_json::Value> {
    let block = match event {
        crate::backend::ProviderEvent::TextDone { text } => {
            crate::view_model::ViewBlock::Paragraph { text: text.clone() }
        }
        crate::backend::ProviderEvent::Refusal { text } => crate::view_model::ViewBlock::Error {
            code: Some("refusal".into()),
            message: text.clone(),
            retryable: false,
        },
        crate::backend::ProviderEvent::Failed { message, retryable } => {
            crate::view_model::ViewBlock::Error {
                code: Some("provider_failed".into()),
                message: message.clone(),
                retryable: *retryable,
            }
        }
        crate::backend::ProviderEvent::ToolCallDone { call } => {
            crate::view_model::ViewBlock::ToolStatus {
                call_id: call.id.clone(),
                name: call.name.clone(),
                status: crate::view_model::ToolStatus::Queued,
                output: None,
            }
        }
        _ => return None,
    };
    serde_json::to_value(block.redacted()).ok()
}

/// Project one scheduler transition onto the public JSONL event stream.
///
/// Provider and agent events describe work *inside* a turn, while the runtime
/// owns admission, queueing, and cancellation.  Dropping the latter made an
/// async client guess whether a request was queued, running, or had actually
/// observed its cancel command.  Keep the payload deliberately small and
/// replay it through the same bounded sequence ledger as every other event.
pub(super) fn write_runtime_lifecycle_event<W: Write>(
    output: &mut W,
    sequence: &mut u64,
    replay: &mut ReplayState,
    work: &AsyncWork,
    event: serde_json::Value,
) -> Result<(), HeadlessError> {
    replay.emission_project = Some(work.project.clone());
    let turn_id = work
        .turn_id
        .lock()
        .map_err(|_| event_mailbox_headless_error())?
        .clone();
    let mut envelope = StdioEvent::new(*sequence, work.id.clone(), turn_id, event);
    envelope.project = replay.emission_project.clone();
    let current = *sequence;
    *sequence = sequence.saturating_add(1);
    let line = encode_line(&envelope)?;
    replay.remember_event(current, line.clone())?;
    output.write_all(line.as_bytes())?;
    output.flush()?;
    Ok(())
}

pub(super) fn write_response<W: Write>(
    output: &mut W,
    response: StdioResponse,
) -> Result<(), HeadlessError> {
    let line = encode_line(&response)?;
    output.write_all(line.as_bytes())?;
    output.flush()?;
    Ok(())
}

pub(super) fn write_cached_response<W: Write>(
    output: &mut W,
    response: StdioResponse,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    let response = replay.project_response(response);
    if let Some(id) = &response.id {
        replay.request_projects.remove(id);
    }
    let request_id = response.id.clone();
    let line = encode_line(&response)?;
    if let Some(request_id) = request_id {
        replay.remember_terminal(request_id, line.clone())?;
    }
    output.write_all(line.as_bytes())?;
    output.flush()?;
    Ok(())
}

pub(super) fn write_events<W: Write>(
    agent: &mut Agent,
    output: &mut W,
    sequence: &mut u64,
    request_id: Option<String>,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    write_buffered_events(
        output,
        sequence,
        request_id,
        agent.take_events(),
        Some(replay),
    )
}

pub(super) fn write_buffered_events<W: Write>(
    output: &mut W,
    sequence: &mut u64,
    request_id: Option<String>,
    events: impl IntoIterator<Item = AgentEvent>,
    replay: Option<&mut ReplayState>,
) -> Result<(), HeadlessError> {
    let mut replay = replay;
    for event in events {
        write_agent_event_line(
            output,
            sequence,
            request_id.clone(),
            &event,
            replay.as_deref_mut(),
        )?;
    }
    output.flush()?;
    Ok(())
}

fn write_agent_event_line<W: Write>(
    output: &mut W,
    sequence: &mut u64,
    request_id: Option<String>,
    event: &AgentEvent,
    replay: Option<&mut ReplayState>,
) -> Result<(), HeadlessError> {
    let mut value = serde_json::to_value(event)?;
    if let Some(block) = agent_event_block(event)
        && let Some(object) = value.as_object_mut()
    {
        object.insert("block".into(), block);
    }
    let turn_id = value
        .get("turn_id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let current = *sequence;
    let view = crate::view_model::ViewEvent::from_agent_event(current, request_id.clone(), event)?;
    value
        .as_object_mut()
        .expect("agent event is an object")
        .insert("view".into(), serde_json::to_value(view)?);
    let mut envelope = StdioEvent::new(current, request_id, turn_id, value);
    envelope.project = replay
        .as_ref()
        .and_then(|state| state.emission_project.clone());
    let line = encode_line(&envelope)?;
    *sequence = sequence.saturating_add(1);
    // Lifecycle events are replayable just like provider deltas. This keeps
    // resume suffixes complete after a reconnect.
    if let Some(replay) = replay {
        replay.remember_event(current, line.clone())?;
    }
    output.write_all(line.as_bytes())?;
    Ok(())
}

fn agent_event_block(event: &AgentEvent) -> Option<serde_json::Value> {
    let block = match event {
        AgentEvent::AssistantMessage { content, .. } => crate::view_model::ViewBlock::Paragraph {
            text: content.clone(),
        },
        AgentEvent::ToolCall { call_id, tool, .. } => crate::view_model::ViewBlock::ToolStatus {
            call_id: call_id.clone(),
            name: tool.clone(),
            status: crate::view_model::ToolStatus::Running,
            output: None,
        },
        AgentEvent::ToolProgress { progress, .. } => match progress.canonical_kind() {
            crate::view_model::ViewEventKind::Block { block } => block,
            _ => return None,
        },
        AgentEvent::ToolResult {
            call_id, success, ..
        } => crate::view_model::ViewBlock::ToolStatus {
            call_id: call_id.clone(),
            name: "tool".into(),
            status: if *success {
                crate::view_model::ToolStatus::Succeeded
            } else {
                crate::view_model::ToolStatus::Failed
            },
            output: None,
        },
        AgentEvent::Error { message } => crate::view_model::ViewBlock::Error {
            code: Some("agent_error".into()),
            message: message.clone(),
            retryable: false,
        },
        // ViewBlock has no warning variant; the code distinguishes severity
        // for JSONL consumers.
        AgentEvent::Warning { message } => crate::view_model::ViewBlock::Error {
            code: Some("agent_warning".into()),
            message: message.clone(),
            retryable: false,
        },
        _ => return None,
    };
    serde_json::to_value(block.redacted()).ok()
}

#[cfg(test)]
mod async_event_buffer_tests {
    use super::super::MAX_REPLAY_TERMINALS;
    use super::super::replay::{RequestIdAdmission, request_fingerprint};
    use super::*;
    use crate::protocol::parse_line;

    #[test]
    fn identified_request_ledger_never_fills_permanently() {
        // ZE-303: completed ids are pruned FIFO; only unresolved ones bound admission.
        let mut state = ReplayState::default();
        for index in 0..20_000 {
            let id = format!("s{index}");
            assert!(matches!(
                state.admit(Some(&id), "fp").unwrap(),
                RequestIdAdmission::New
            ));
            state.remember_terminal(id, "{}\n".into()).unwrap();
        }
        assert!(state.completed.len() <= 16_384 + MAX_REPLAY_TERMINALS);
        // The newest id still replays; a fresh id is still admitted.
        assert!(matches!(
            state.admit(Some("s19999"), "fp").unwrap(),
            RequestIdAdmission::Replay
        ));
        assert!(matches!(
            state.admit(Some("fresh"), "fp").unwrap(),
            RequestIdAdmission::New
        ));
    }

    #[test]
    fn provider_failed_block_reports_the_error_retryability() {
        for retryable in [false, true] {
            let block = provider_event_block(&ProviderEvent::Failed {
                message: "context_length_exceeded".into(),
                retryable,
            })
            .unwrap();
            assert_eq!(block["retryable"], retryable, "{block}");
        }
    }

    fn agent_events(drained: MailboxDrain) -> (Vec<AgentEvent>, DroppedEvents) {
        let events = drained
            .events
            .into_iter()
            .filter_map(|event| match event {
                MailboxEvent::Agent(event) => Some(event),
                MailboxEvent::Provider(_) => None,
            })
            .collect();
        (events, drained.agent_dropped)
    }

    fn provider_events(drained: MailboxDrain) -> (Vec<ProviderEvent>, DroppedEvents) {
        let events = drained
            .events
            .into_iter()
            .filter_map(|event| match event {
                MailboxEvent::Provider(event) => Some(event),
                MailboxEvent::Agent(_) => None,
            })
            .collect();
        (events, drained.provider_dropped)
    }

    #[test]
    fn admission_still_takes_priority_over_a_full_tool_lifecycle_mailbox() {
        let mut buffer = AsyncEventBuffer::default();
        for index in 0..MAX_ASYNC_AGENT_EVENTS {
            buffer.push_agent(AgentEvent::ToolCall {
                turn_id: "turn".into(),
                call_id: format!("call-{index}"),
                tool: "run_command".into(),
            });
        }
        buffer.push_agent(AgentEvent::TurnAccepted {
            turn_id: "admitted".into(),
            mode: crate::protocol::TurnMode::StartIfIdle,
        });
        let (events, dropped) = agent_events(buffer.take_ordered());
        assert!(events.iter().any(|e| matches!(e,
            AgentEvent::TurnAccepted { turn_id, .. } if turn_id == "admitted")));
        assert!(dropped.count > 0);
    }

    #[test]
    fn agent_lifecycle_events_project_to_canonical_blocks() {
        let running = agent_event_block(&AgentEvent::ToolCall {
            turn_id: "turn".into(),
            call_id: "call".into(),
            tool: "read_file".into(),
        })
        .unwrap();
        assert_eq!(running["kind"], "tool_status");
        assert_eq!(running["status"], "running");
        let failed = agent_event_block(&AgentEvent::ToolResult {
            turn_id: "turn".into(),
            call_id: "call".into(),
            success: false,
        })
        .unwrap();
        assert_eq!(failed["status"], "failed");
    }

    #[test]
    fn oversized_provider_event_is_counted_but_never_retained() {
        let event = ProviderEvent::TextDelta {
            delta: "x".repeat(MAX_ASYNC_PROVIDER_BYTES),
        };
        let expected_bytes = serialized_event_len(&event);
        assert!(expected_bytes > MAX_ASYNC_PROVIDER_BYTES);

        let mut buffer = AsyncEventBuffer::default();
        buffer.push_provider(event);
        assert!(buffer.provider.is_empty());
        assert_eq!(buffer.provider_bytes, 0);

        let (events, dropped) = provider_events(buffer.take_ordered());
        assert!(events.is_empty());
        assert_eq!(
            dropped,
            DroppedEvents {
                count: 1,
                bytes: expected_bytes as u64,
            }
        );
        assert_eq!(buffer.provider_bytes, 0);
        assert_eq!(buffer.provider_dropped, DroppedEvents::default());
    }

    #[test]
    fn provider_byte_budget_and_take_reset_all_accounting() {
        let first = ProviderEvent::TextDelta {
            delta: "a".repeat(MAX_ASYNC_PROVIDER_BYTES / 2),
        };
        let second = ProviderEvent::TextDelta {
            delta: "b".repeat(MAX_ASYNC_PROVIDER_BYTES / 2),
        };
        let first_bytes = serialized_event_len(&first);
        let second_bytes = serialized_event_len(&second);
        assert!(first_bytes.saturating_add(second_bytes) > MAX_ASYNC_PROVIDER_BYTES);

        let mut buffer = AsyncEventBuffer::default();
        buffer.push_provider(first);
        buffer.push_provider(second);
        assert_eq!(buffer.provider.len(), 1);
        assert_eq!(buffer.provider_bytes, first_bytes);

        let (events, dropped) = provider_events(buffer.take_ordered());
        assert_eq!(events.len(), 1);
        assert_eq!(dropped.count, 1);
        assert_eq!(dropped.bytes, second_bytes as u64);
        assert!(buffer.provider.is_empty());
        assert_eq!(buffer.provider_bytes, 0);
        assert_eq!(buffer.provider_dropped, DroppedEvents::default());

        buffer.push_provider(ProviderEvent::Completed {
            response_id: None,
            model: None,
        });
        assert_eq!(provider_events(buffer.take_ordered()).0.len(), 1);
    }

    #[test]
    fn agent_admission_drain_and_oversize_drop_keep_exact_bytes() {
        let recovery = AgentEvent::Error {
            message: "recoverable".into(),
        };
        let accepted = AgentEvent::TurnAccepted {
            turn_id: "turn-byte-accounting".into(),
            mode: crate::protocol::TurnMode::StartIfIdle,
        };
        let recovery_bytes = serialized_event_len(&recovery);
        let accepted_bytes = serialized_event_len(&accepted);
        let mut buffer = AsyncEventBuffer::default();
        buffer.push_agent(recovery);
        buffer.push_agent(accepted);
        assert_eq!(buffer.agent_bytes, recovery_bytes + accepted_bytes);

        let admission = agent_events(buffer.take_ordered()).0;
        assert_eq!(admission.len(), 2);
        assert!(buffer.agent.is_empty());
        assert_eq!(buffer.agent_bytes, 0);

        let oversized = AgentEvent::Error {
            message: "z".repeat(MAX_ASYNC_AGENT_BYTES),
        };
        let oversized_bytes = serialized_event_len(&oversized);
        assert!(oversized_bytes > MAX_ASYNC_AGENT_BYTES);
        buffer.push_agent(oversized);
        assert!(buffer.agent.is_empty());
        assert_eq!(buffer.agent_bytes, 0);

        let (events, dropped) = agent_events(buffer.take_ordered());
        assert!(events.is_empty());
        assert_eq!(dropped.count, 1);
        assert_eq!(dropped.bytes, oversized_bytes as u64);
        assert_eq!(buffer.agent_dropped, DroppedEvents::default());
        assert_eq!(buffer.agent_bytes, 0);
    }

    #[test]
    fn admission_marker_survives_full_count_mailbox() {
        let filler = AgentEvent::Error {
            message: "filler".into(),
        };
        let accepted = AgentEvent::TurnAccepted {
            turn_id: "turn-priority-count".into(),
            mode: crate::protocol::TurnMode::StartIfIdle,
        };
        let mut buffer = AsyncEventBuffer::default();
        for _ in 0..MAX_ASYNC_AGENT_EVENTS {
            buffer.push_agent(filler.clone());
        }
        assert_eq!(buffer.agent.len(), MAX_ASYNC_AGENT_EVENTS);

        buffer.push_agent(accepted.clone());

        assert_eq!(buffer.agent.len(), MAX_ASYNC_AGENT_EVENTS);
        assert!(buffer.agent.iter().any(|event| event.event == accepted));
        assert_eq!(buffer.agent_dropped.count, 1);
        let admission = agent_events(buffer.take_ordered()).0;
        assert!(admission.iter().any(|event| event == &accepted));
    }

    #[test]
    fn admission_marker_survives_full_byte_mailbox() {
        let accepted = AgentEvent::TurnAccepted {
            turn_id: "turn-priority-bytes".into(),
            mode: crate::protocol::TurnMode::StartIfIdle,
        };
        let accepted_bytes = serialized_event_len(&accepted);
        // Leave the filler just below the aggregate limit, but not enough
        // room for the marker. The priority path must evict that ordinary
        // event and retain the admission boundary.
        let filler = AgentEvent::Error {
            message: "x".repeat(
                MAX_ASYNC_AGENT_BYTES
                    .saturating_sub(accepted_bytes)
                    .saturating_add(1),
            ),
        };
        let filler_bytes = serialized_event_len(&filler);
        assert!(filler_bytes <= MAX_ASYNC_AGENT_BYTES);
        assert!(filler_bytes.saturating_add(accepted_bytes) > MAX_ASYNC_AGENT_BYTES);

        let mut buffer = AsyncEventBuffer::default();
        buffer.push_agent(filler);
        assert_eq!(buffer.agent.len(), 1);
        buffer.push_agent(accepted.clone());

        assert_eq!(buffer.agent.len(), 1);
        assert!(buffer.agent.iter().any(|event| event.event == accepted));
        assert_eq!(buffer.agent_dropped.count, 1);
        assert_eq!(buffer.agent_dropped.bytes, filler_bytes as u64);
        assert!(
            agent_events(buffer.take_ordered())
                .0
                .iter()
                .any(|event| event == &accepted)
        );
    }

    #[test]
    fn mailbox_drains_provider_and_tool_events_in_production_order() {
        let mut buffer = AsyncEventBuffer::default();
        buffer.push_agent(AgentEvent::TurnAccepted {
            turn_id: "turn".into(),
            mode: crate::protocol::TurnMode::StartOrSteer,
        });
        buffer.push_provider(ProviderEvent::TextDelta {
            delta: "before".into(),
        });
        buffer.push_agent(AgentEvent::ToolCall {
            turn_id: "turn".into(),
            call_id: "call".into(),
            tool: "run_command".into(),
        });
        buffer.push_agent(AgentEvent::ToolResult {
            turn_id: "turn".into(),
            call_id: "call".into(),
            success: true,
        });
        buffer.push_provider(ProviderEvent::TextDelta {
            delta: "after".into(),
        });
        let labels: Vec<String> = buffer
            .take_ordered()
            .events
            .into_iter()
            .map(|event| match event {
                MailboxEvent::Provider(ProviderEvent::TextDelta { delta }) => delta,
                MailboxEvent::Provider(_) => "provider".into(),
                MailboxEvent::Agent(AgentEvent::TurnAccepted { .. }) => "accepted".into(),
                MailboxEvent::Agent(AgentEvent::ToolCall { .. }) => "call".into(),
                MailboxEvent::Agent(AgentEvent::ToolResult { .. }) => "result".into(),
                MailboxEvent::Agent(_) => "agent".into(),
            })
            .collect();
        assert_eq!(labels, ["accepted", "before", "call", "result", "after"]);
        assert!(buffer.provider.is_empty() && buffer.agent.is_empty());
        assert_eq!((buffer.provider_bytes, buffer.agent_bytes), (0, 0));
    }

    #[test]
    fn interleaved_admission_markers_are_drained_before_provider_events() {
        let first = AgentEvent::TurnAccepted {
            turn_id: "turn-first".into(),
            mode: crate::protocol::TurnMode::StartIfIdle,
        };
        let second = AgentEvent::TurnRejected {
            reason: crate::core::NotSubmittedReason::NotIdle,
        };
        let middle = AgentEvent::Error {
            message: "middle".into(),
        };
        let mut buffer = AsyncEventBuffer::default();
        buffer.push_agent(first.clone());
        buffer.push_agent(middle.clone());
        buffer.push_agent(second.clone());
        buffer.push_provider(ProviderEvent::TextDelta {
            delta: "after admission".into(),
        });

        let drained = buffer.take_ordered().events;
        assert!(matches!(
            drained.last(),
            Some(MailboxEvent::Provider(ProviderEvent::TextDelta { .. }))
        ));
        let drained = drained
            .into_iter()
            .filter_map(|event| match event {
                MailboxEvent::Agent(event) => Some(event),
                MailboxEvent::Provider(_) => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(drained, vec![first, middle, second]);
        assert!(buffer.agent.is_empty());
        assert_eq!(buffer.agent_bytes, 0);
    }

    #[test]
    fn historical_runtime_intent_request_fingerprint_stays_stable() {
        for text in [
            "/compete audit owners",
            "/loop start review",
            "/addloop start review",
            "/sync add feature",
            "/execute start BP-1",
            "/explore why sse stalls",
        ] {
            let v1 = parse_line(&format!(
                "{{\"schema_version\":1,\"type\":\"command\",\"id\":\"r1\",\"text\":{text:?}}}"
            ))
            .unwrap();
            let v2_slash = parse_line(&format!(
                "{{\"schema_version\":2,\"type\":\"slash\",\"id\":\"r2\",\"message\":{text:?}}}"
            ))
            .unwrap();
            assert_eq!(
                request_fingerprint(&v1).unwrap(),
                request_fingerprint(&v2_slash).unwrap(),
                "historical runtime-intent replay fingerprint drifted for {text}"
            );
        }
        let status_v1 =
            parse_line(r#"{"schema_version":1,"type":"command","id":"s1","text":"/status"}"#)
                .unwrap();
        let status_v2 =
            parse_line(r#"{"schema_version":2,"type":"command","id":"s2","text":"/status"}"#)
                .unwrap();
        assert_ne!(
            request_fingerprint(&status_v1).unwrap(),
            request_fingerprint(&status_v2).unwrap()
        );
    }

    #[test]
    fn async_event_buffer_is_lazy_zero_capacity_and_4mib_bounded() {
        assert_eq!(MAX_ASYNC_PROVIDER_BYTES, 4 * 1024 * 1024);
        assert_eq!(MAX_ASYNC_AGENT_BYTES, 4 * 1024 * 1024);
        let mut buffer = AsyncEventBuffer::default();
        assert_eq!(buffer.provider.capacity(), 0);
        assert_eq!(buffer.agent.capacity(), 0);
        buffer.push_provider(ProviderEvent::TextDelta {
            delta: "hello".into(),
        });
        buffer.push_agent(AgentEvent::Error {
            message: "notice".into(),
        });
        let drained = buffer.take_ordered();
        assert_eq!(drained.events.len(), 2);
        assert_eq!(buffer.provider.capacity(), 0);
        assert_eq!(buffer.agent.capacity(), 0);
    }
}
