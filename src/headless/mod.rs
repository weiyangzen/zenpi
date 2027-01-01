//! Strict stdin/stdout JSONL mode.
//!
//! Only this module owns wire I/O.  The core remains synchronous and
//! testable, while composed agents can connect with a pipe and receive one
//! correlated response per input line.

use std::{
    io::{self, BufRead, Write},
    time::Duration,
};

use thiserror::Error;

use crate::{
    core::{Agent, AgentError},
    protocol::StdioResponse,
};

mod async_loop;
mod dispatch;
mod dispatch_host;
mod dispatch_slash;
mod event_buffer;
pub mod host_bridge;
mod replay;
pub mod session_router;
pub mod slim;
mod views;

use async_loop::run_async_stdio;
use event_buffer::write_response;

pub use dispatch_slash::{approval_mode_label, respond_to_slash_approval};
pub use views::{
    collect_resource_snapshot, collect_resource_snapshot_at, compact_context_view, footprint_gate,
    inspect_checkpoint, list_session_summaries, mailbox_slash_view, master_session_command,
    open_session_path, own_footprint, recovery_view, resume_last_session_view, resume_session_view,
    serialized_resource_snapshot, session_gc_view, session_gc_view_at, session_lifecycle_view,
    session_list_view, session_maintenance_view, session_search_view, session_search_view_in,
};
pub(crate) use views::{open_session_path_with_commit, resume_last_session_view_with_commit};

const MAX_REPLAY_EVENTS: usize = 4096;
/// Keep terminal response replay bounded even when a long-lived client uses a
/// unique request ID for every turn.  Event replay and terminal replay have
/// separate budgets because terminal lines can contain a complete answer.
const MAX_REPLAY_TERMINALS: usize = 256;
const MAX_REPLAY_TERMINAL_BYTES: usize = 16 * 1024 * 1024;
/// Steers can arrive faster than the active worker can be cancelled and
/// reissued.  Refuse excess intents instead of retaining an unbounded FIFO.
const MAX_PENDING_STEERS: usize = 128;
/// A provider can produce progress faster than a composed client can drain
/// stdout. Keep each request mailbox bounded and report loss explicitly
/// rather than allowing a long-lived process to grow without limit.
const MAX_ASYNC_PROVIDER_EVENTS: usize = 4096;
const MAX_ASYNC_AGENT_EVENTS: usize = 4096;
/// Per-request aggregate limits for events waiting behind a slow stdout
/// consumer. Counts alone are insufficient because one provider delta or
/// agent error can contain substantially more data than thousands of normal
/// lifecycle markers.
const MAX_ASYNC_PROVIDER_BYTES: usize = 4 * 1024 * 1024;
const MAX_ASYNC_AGENT_BYTES: usize = 4 * 1024 * 1024;
/// An explicit shutdown is a cancellation request and gets only a short grace
/// period before the runner is stopped. Plain stdin EOF is different: it is
/// the normal completion signal for one-shot pipelines, so admitted work must
/// drain instead of being relabelled as cancelled.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(250);
/// Explicit paths accepted by host-side inspection commands are workspace
/// relative. Keep the same byte bound as the protocol path field even when a
/// caller reaches these helpers directly.
const MAX_WORKSPACE_PATH_BYTES: usize = 4096;
/// A domain listing is a terminal response, not a file transfer. Keep it well
/// below the replay/cache budget so one `/blueprint show` can always be
/// replayed by request ID.
const MAX_DOMAIN_VIEW_BYTES: usize = 512 * 1024;
/// Keep slash-session recovery useful without turning one response into a
/// transcript dump.  The cursor in the response lets callers request the
/// following page with another `/resume <sequence>` command.
const MAX_SLASH_RESUME_RECORDS: usize = 128;
const MAX_SLASH_RESUME_BYTES: usize = 128 * 1024;
const MAX_SLASH_RESUME_EVENT_BYTES: usize = 8 * 1024;
/// A GC response is an audit receipt, not a directory listing. Keep the
/// serialized owner result comfortably below the replay-cache line budget.
const MAX_SESSION_GC_RECEIPT_BYTES: usize = 64 * 1024;

/// Default bound on how long a host keeps draining admitted work after stdin
/// reaches EOF. One-shot pipelines (`printf … | zenpi --mode headless`) wait
/// for their turn; a wedged provider can no longer hold the process forever.
pub const DEFAULT_EOF_DRAIN: Duration = Duration::from_secs(600);
/// Environment override for [`DEFAULT_EOF_DRAIN`], in whole seconds.
pub const EOF_DRAIN_ENV: &str = "ZENPI_HEADLESS_EOF_DRAIN_SECS";
/// Bound on waiting for close hooks of an owner still held by a detached job.
const CLOSE_HOOK_DEADLINE: Duration = Duration::from_secs(10);

/// Lifecycle knobs of the asynchronous headless host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadlessOptions {
    /// After stdin EOF, admitted requests may finish for this long before the
    /// runtime is shut down (which cancels them with a terminal response).
    pub eof_drain: Duration,
    /// Wire event format (`Full` default or `Slim` zero-DOM deltas).
    pub event_format: slim::EventFormat,
    /// Pinned-active LRU capacity for single-process multi-session routing.
    pub max_resident_sessions: usize,
}

impl Default for HeadlessOptions {
    fn default() -> Self {
        Self {
            eof_drain: DEFAULT_EOF_DRAIN,
            event_format: slim::EventFormat::Full,
            max_resident_sessions: session_router::DEFAULT_MAX_RESIDENT_SESSIONS,
        }
    }
}

impl HeadlessOptions {
    /// Defaults overridden by `ZENPI_HEADLESS_EOF_DRAIN_SECS` when it holds a
    /// whole number of seconds.
    pub fn from_env() -> Result<Self, String> {
        let mut options = Self::default();
        if let Some(raw) = std::env::var_os(EOF_DRAIN_ENV) {
            let seconds = raw
                .to_str()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .ok_or_else(|| format!("{EOF_DRAIN_ENV} must be a whole number of seconds"))?;
            options.eof_drain = Duration::from_secs(seconds);
        }
        Ok(options)
    }
}

/// Set by the SIGTERM handler; the async host loop treats it as `shutdown`.
static TERMINATION_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn termination_requested() -> bool {
    TERMINATION_REQUESTED.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(unix)]
extern "C" fn request_termination(_signal: libc::c_int) {
    // Only an atomic store: async-signal-safe.
    TERMINATION_REQUESTED.store(true, std::sync::atomic::Ordering::Release);
}

/// Make SIGTERM behave like a `shutdown` request for the process-wide headless
/// host: admitted work gets its terminal response, the transport WAL is
/// closed cleanly and the process exits 0. The handler is one-shot
/// (`SA_RESETHAND`), so a second SIGTERM still terminates immediately.
#[cfg(unix)]
pub fn install_termination_handler() -> io::Result<()> {
    let handler: extern "C" fn(libc::c_int) = request_termination;
    // SAFETY: an all-zero `sigaction` is a valid starting value; the mask is
    // then initialised by `sigemptyset`, and the installed handler only
    // performs an atomic store, which is async-signal-safe.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART | libc::SA_RESETHAND;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Signals are a Unix lifecycle; other platforms keep their default action.
#[cfg(not(unix))]
pub fn install_termination_handler() -> io::Result<()> {
    Ok(())
}

#[derive(Debug, Error)]
pub enum HeadlessError {
    #[error("headless I/O: {0}")]
    Io(#[from] io::Error),
    #[error("headless encoding: {0}")]
    Encoding(#[from] serde_json::Error),
    #[error("headless agent: {0}")]
    Agent(#[from] AgentError),
    #[error("headless persistence: {0}")]
    Session(#[from] crate::session::SessionError),
    #[error("headless view model: {0}")]
    View(#[from] crate::view_model::ViewModelError),
}

/// Result of consuming one LF-delimited frame. The frame bytes themselves are
/// retained in the caller-provided buffer so the loop can reuse its capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frame {
    Eof,
    Data,
    TooLong,
}

/// Consume exactly one frame without allocating in proportion to an
/// overlong line. A final unterminated frame at EOF is valid JSONL input and
/// is returned as `Data`; an empty input at EOF returns `Eof`.
fn read_frame<R: BufRead>(input: &mut R, frame: &mut Vec<u8>) -> io::Result<Frame> {
    frame.clear();
    let mut saw_bytes = false;
    let mut too_long = false;
    let limit = crate::protocol::MAX_LINE_BYTES;

    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            if !saw_bytes {
                return Ok(Frame::Eof);
            }
            return Ok(if too_long {
                Frame::TooLong
            } else {
                Frame::Data
            });
        }
        saw_bytes = true;

        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let payload_len = newline.unwrap_or(chunk.len());
        if !too_long {
            // Retain one byte beyond the limit so the boundary check is
            // exact, then discard the rest while consuming the frame.
            let remaining = limit.saturating_add(1).saturating_sub(frame.len());
            let copy_len = payload_len.min(remaining);
            frame.extend_from_slice(&chunk[..copy_len]);
            if frame.len() > limit {
                too_long = true;
                frame.clear();
            }
        }

        let consumed = newline.map_or(chunk.len(), |index| index + 1);
        input.consume(consumed);
        if newline.is_some() {
            return Ok(if too_long {
                Frame::TooLong
            } else {
                Frame::Data
            });
        }
    }
}

/// Report a startup failure that happens before the host loop exists (for
/// example `session_locked`) as one protocol error frame on stdout.
pub fn write_startup_error(code: &str, message: &str) {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    let response = StdioResponse::error_with_code(None, "stdio", code, message)
        .for_version(crate::protocol::PROTOCOL_VERSION);
    if let Err(error) = write_response(&mut output, response) {
        eprintln!("zenpi: could not report {code} on stdout: {error}");
    }
}

/// Owned stdio entry point used by the binary. Input is read on a dedicated
/// thread while provider/tool work runs through the bounded runtime, so a
/// slow provider cannot stop headless clients from sending status or follow-up
/// commands.
pub fn run_stdio_owned(agent: Agent) -> Result<(), HeadlessError> {
    run_stdio_owned_with(agent, HeadlessOptions::default())
}

/// [`run_stdio_owned`] with explicit lifecycle options.
pub fn run_stdio_owned_with(agent: Agent, options: HeadlessOptions) -> Result<(), HeadlessError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    run_async_stdio(agent, stdin, stdout, options)
}

/// Asynchronous transport over caller-owned streams. This is public so PTY
/// and reconnect tests can exercise the production scheduler without taking
/// process-global stdin/stdout.
pub fn run_async_streams<R: io::Read + Send + 'static, W: Write>(
    agent: Agent,
    input: R,
    output: W,
) -> Result<(), HeadlessError> {
    run_async_stdio(agent, input, output, HeadlessOptions::default())
}

/// [`run_async_streams`] with explicit lifecycle options.
pub fn run_async_streams_with<R: io::Read + Send + 'static, W: Write>(
    agent: Agent,
    input: R,
    output: W,
    options: HeadlessOptions,
) -> Result<(), HeadlessError> {
    run_async_stdio(agent, input, output, options)
}
