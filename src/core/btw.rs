//! Honest zero-Tokio two-tier `/btw` engine (`ZPP-017`).
//!
//! - Read-only intra-process `/btw <question>` runs on bounded `128 KiB`-stack
//!   OS threads (`thread::Builder::new().stack_size(128 * 1024)` -> `~24-32 KiB`
//!   faulted PSS) gated by a `Mutex`/`Condvar` permit limiter (`16` permits).
//! - Shares `Arc<LineageSnapshot>` + `Arc<[SpineEntryV1]>` (zero prefix page
//!   duplication) and a shared `ureq::Agent` HTTP/1.1 keep-alive pool.
//! - Instant `Esc` cancellation sets an `AtomicBool` observed inside
//!   `crate::backend::transport::with_cancellation` to abort sockets cleanly.
//! - Mutating work routes to `BtwExecutionTier::ProcessIsolatedDag` (`src/dag.rs`);
//!   remote `ssh://` workspaces route to `BtwExecutionTier::RemoteHeadlessJsonl`.
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::backend::transport;
use crate::slab::{LineageSnapshot, SpineEntryV1, trim_allocator_heaps};
use crate::synergy::btw_contract::{
    BTW_CONTRACT_SCHEMA_VERSION, BTW_MAX_CONCURRENT_PERMITS, BTW_WORKER_STACK_BYTES,
    BtwContractError, BtwEvent, BtwExecutionTier, BtwMetrics, BtwReceipt, BtwRequest, BtwStatus,
};

/// Bounded `Mutex` + `Condvar` concurrency permit limiter (zero Tokio!).
#[derive(Debug)]
pub struct BtwPermitPool {
    max_permits: usize,
    state: Mutex<PermitState>,
    cv: Condvar,
    peak_concurrent: AtomicUsize,
}

#[derive(Debug, Default)]
struct PermitState {
    in_flight: usize,
}

/// RAII permit guard releasing the slot and notifying one waiter on `Drop`.
#[derive(Debug)]
pub struct BtwPermitGuard {
    pool: Arc<BtwPermitPool>,
}

impl Drop for BtwPermitGuard {
    fn drop(&mut self) {
        let mut st = self
            .pool
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.in_flight = st.in_flight.saturating_sub(1);
        self.pool.cv.notify_one();
    }
}

impl BtwPermitPool {
    pub fn new(max_permits: usize) -> Arc<Self> {
        Arc::new(Self {
            max_permits: max_permits.max(1),
            state: Mutex::new(PermitState::default()),
            cv: Condvar::new(),
            peak_concurrent: AtomicUsize::new(0),
        })
    }

    pub fn max_permits(&self) -> usize {
        self.max_permits
    }

    pub fn in_flight(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .in_flight
    }

    pub fn peak_concurrent(&self) -> usize {
        self.peak_concurrent.load(Ordering::Acquire)
    }

    /// Block until a permit is available or `cancelled` fires (`Esc`).
    pub fn acquire(
        self: &Arc<Self>,
        cancelled: &AtomicBool,
    ) -> Result<BtwPermitGuard, &'static str> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while st.in_flight >= self.max_permits {
            if cancelled.load(Ordering::Acquire) {
                return Err("cancelled while waiting for /btw permit");
            }
            let (guard, _) = self
                .cv
                .wait_timeout(st, Duration::from_millis(10))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st = guard;
        }
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled before /btw start");
        }
        st.in_flight += 1;
        let current = st.in_flight;
        self.peak_concurrent.fetch_max(current, Ordering::AcqRel);
        Ok(BtwPermitGuard {
            pool: Arc::clone(self),
        })
    }
}

/// Pluggable execution callback run inside the bounded `128 KiB`-stack worker
/// thread with `transport::with_cancellation` active.
pub type BtwRunnerFn = Arc<
    dyn Fn(
            &BtwRequest,
            &LineageSnapshot,
            &[SpineEntryV1],
            &ureq::Agent,
            &dyn Fn() -> bool,
            &mut dyn FnMut(BtwEvent),
        ) -> Result<String, String>
        + Send
        + Sync,
>;

/// Handle to an in-flight intra-process `/btw` worker thread.
pub struct BtwHandle {
    request_id: String,
    cancel_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<BtwReceipt>>,
}

impl BtwHandle {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// Trigger instant cancellation (`Esc`); observed both while waiting on the
    /// `Condvar(16)` permit limiter and inside `transport::with_cancellation`.
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Acquire)
    }

    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel_flag)
    }

    /// Wait for the bounded `/btw` worker to finish and return its receipt.
    pub fn join(mut self) -> BtwReceipt {
        match self.join.take() {
            Some(handle) => handle.join().unwrap_or_else(|_| BtwReceipt {
                schema_version: BTW_CONTRACT_SCHEMA_VERSION,
                request_id: self.request_id.clone(),
                status: BtwStatus::Failed,
                answer: String::new(),
                metrics: BtwMetrics {
                    tier: BtwExecutionTier::IntraProcessReadOnly,
                    stack_size_bytes: BTW_WORKER_STACK_BYTES,
                    cancelled: self.is_cancelled(),
                    ..BtwMetrics::default()
                },
                error: Some("btw worker thread panicked".into()),
            }),
            None => BtwReceipt {
                schema_version: BTW_CONTRACT_SCHEMA_VERSION,
                request_id: self.request_id.clone(),
                status: BtwStatus::Cancelled,
                answer: String::new(),
                metrics: BtwMetrics {
                    tier: BtwExecutionTier::IntraProcessReadOnly,
                    stack_size_bytes: BTW_WORKER_STACK_BYTES,
                    cancelled: true,
                    ..BtwMetrics::default()
                },
                error: None,
            },
        }
    }
}

/// Zero-Tokio two-tier `/btw` scheduler sharing one `Condvar(16)` permit pool
/// and one `ureq::Agent` keep-alive pool across concurrent side-questions.
#[derive(Clone)]
pub struct BtwEngine {
    permits: Arc<BtwPermitPool>,
    http_agent: Arc<ureq::Agent>,
    stack_size_bytes: usize,
}

impl Default for BtwEngine {
    fn default() -> Self {
        Self::new(BTW_MAX_CONCURRENT_PERMITS)
    }
}

impl BtwEngine {
    pub fn new(max_permits: usize) -> Self {
        let cfg = ureq::config::Config::builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build();
        let agent = transport::client(cfg);
        Self {
            permits: BtwPermitPool::new(max_permits),
            http_agent: Arc::new(agent),
            stack_size_bytes: BTW_WORKER_STACK_BYTES,
        }
    }

    /// Two-tier routing decision:
    /// - Remote `ssh://` workspace -> `RemoteHeadlessJsonl` (`0` local `mmap`)
    /// - Mutating tools requested -> `ProcessIsolatedDag` (`src/dag.rs`)
    /// - Read-only local question -> `IntraProcessReadOnly` (`128 KiB` stack + `Condvar(16)`)
    pub const fn select_tier(
        is_remote_ssh: bool,
        mutating_tools_requested: bool,
    ) -> BtwExecutionTier {
        if is_remote_ssh {
            BtwExecutionTier::RemoteHeadlessJsonl
        } else if mutating_tools_requested {
            BtwExecutionTier::ProcessIsolatedDag
        } else {
            BtwExecutionTier::IntraProcessReadOnly
        }
    }

    pub fn permit_pool(&self) -> &Arc<BtwPermitPool> {
        &self.permits
    }

    pub fn http_agent(&self) -> &Arc<ureq::Agent> {
        &self.http_agent
    }

    pub const fn stack_size_bytes(&self) -> usize {
        self.stack_size_bytes
    }

    /// Spawn a read-only intra-process `/btw` worker on a `128 KiB`-stack OS
    /// thread gated by `Condvar(16)`, sharing `prefix` + `spine` by `Arc` with
    /// zero prefix page duplication and instant `transport::with_cancellation`.
    pub fn spawn_read_only(
        &self,
        request: BtwRequest,
        prefix: Arc<LineageSnapshot>,
        spine: Arc<[SpineEntryV1]>,
        runner: BtwRunnerFn,
        on_event: Option<Arc<dyn Fn(BtwEvent) + Send + Sync>>,
    ) -> Result<BtwHandle, BtwContractError> {
        request.validate()?;
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel_flag);
        let permits = Arc::clone(&self.permits);
        let http_agent = Arc::clone(&self.http_agent);
        let stack_size = self.stack_size_bytes;
        let request_id = request.request_id.clone();
        let spawned_at = Instant::now();

        let thread_name = format!("zenpi-btw-{}", &request_id[..request_id.len().min(20)]);
        let join = thread::Builder::new()
            .name(thread_name)
            .stack_size(stack_size)
            .spawn(move || {
                let shared_prefix_extents = prefix.extent_count();
                let shared_prefix_entries = spine.len();
                let shared_prefix_bytes: usize =
                    prefix.extents.iter().map(|e| e.effective_len()).sum();

                let emit = |ev: BtwEvent| {
                    if let Some(cb) = &on_event {
                        cb(ev);
                    }
                };

                let _permit = match permits.acquire(&cancel_worker) {
                    Ok(guard) => guard,
                    Err(_) => {
                        emit(BtwEvent::Cancelled {
                            request_id: request.request_id.clone(),
                        });
                        return BtwReceipt {
                            schema_version: BTW_CONTRACT_SCHEMA_VERSION,
                            request_id: request.request_id,
                            status: BtwStatus::Cancelled,
                            answer: String::new(),
                            metrics: BtwMetrics {
                                tier: BtwExecutionTier::IntraProcessReadOnly,
                                shared_prefix_extents,
                                shared_prefix_entries,
                                shared_prefix_bytes,
                                stack_size_bytes: stack_size,
                                spawn_to_wire_us: spawned_at.elapsed().as_micros() as u64,
                                cancelled: true,
                            },
                            error: None,
                        };
                    }
                };

                emit(BtwEvent::Started {
                    request_id: request.request_id.clone(),
                    tier: BtwExecutionTier::IntraProcessReadOnly,
                });

                let spawn_to_wire_us = spawned_at.elapsed().as_micros() as u64;
                let is_cancelled = || cancel_worker.load(Ordering::Acquire);
                let mut sink = |ev: BtwEvent| emit(ev);

                let outcome = transport::with_cancellation(&is_cancelled, || {
                    runner(
                        &request,
                        &prefix,
                        &spine,
                        &http_agent,
                        &is_cancelled,
                        &mut sink,
                    )
                });

                // Post-turn allocator trim to keep dirty RSS bounded after side-turn.
                trim_allocator_heaps();

                let cancelled = cancel_worker.load(Ordering::Acquire);
                match (cancelled, outcome) {
                    (false, Ok(answer)) => {
                        emit(BtwEvent::Completed {
                            request_id: request.request_id.clone(),
                            answer: answer.clone(),
                        });
                        BtwReceipt {
                            schema_version: BTW_CONTRACT_SCHEMA_VERSION,
                            request_id: request.request_id,
                            status: BtwStatus::Completed,
                            answer,
                            metrics: BtwMetrics {
                                tier: BtwExecutionTier::IntraProcessReadOnly,
                                shared_prefix_extents,
                                shared_prefix_entries,
                                shared_prefix_bytes,
                                stack_size_bytes: stack_size,
                                spawn_to_wire_us,
                                cancelled: false,
                            },
                            error: None,
                        }
                    }
                    (true, _) => {
                        emit(BtwEvent::Cancelled {
                            request_id: request.request_id.clone(),
                        });
                        BtwReceipt {
                            schema_version: BTW_CONTRACT_SCHEMA_VERSION,
                            request_id: request.request_id,
                            status: BtwStatus::Cancelled,
                            answer: String::new(),
                            metrics: BtwMetrics {
                                tier: BtwExecutionTier::IntraProcessReadOnly,
                                shared_prefix_extents,
                                shared_prefix_entries,
                                shared_prefix_bytes,
                                stack_size_bytes: stack_size,
                                spawn_to_wire_us,
                                cancelled: true,
                            },
                            error: None,
                        }
                    }
                    (false, Err(err)) => {
                        emit(BtwEvent::Failed {
                            request_id: request.request_id.clone(),
                            error: err.clone(),
                        });
                        BtwReceipt {
                            schema_version: BTW_CONTRACT_SCHEMA_VERSION,
                            request_id: request.request_id,
                            status: BtwStatus::Failed,
                            answer: String::new(),
                            metrics: BtwMetrics {
                                tier: BtwExecutionTier::IntraProcessReadOnly,
                                shared_prefix_extents,
                                shared_prefix_entries,
                                shared_prefix_bytes,
                                stack_size_bytes: stack_size,
                                spawn_to_wire_us,
                                cancelled: false,
                            },
                            error: Some(err),
                        }
                    }
                }
            })
            .expect("OS thread spawn for bounded 128 KiB /btw worker");

        Ok(BtwHandle {
            request_id,
            cancel_flag,
            join: Some(join),
        })
    }

    /// Execute a real blocking HTTP POST on the shared `ureq::Agent` keep-alive
    /// pool under `transport::with_cancellation` (helper for live HTTP `/btw`).
    pub fn post_json_cancelable(
        agent: &ureq::Agent,
        url: &str,
        body: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, String> {
        let req = agent
            .post(url)
            .header("content-type", "application/json")
            .header("accept-encoding", "identity");
        let mut resp = transport::send_bytes(req, body, cancelled).map_err(|e| e.to_string())?;
        transport::read_bytes(resp.body_mut(), 4 * 1024 * 1024, cancelled)
            .map_err(|e| e.to_string())
    }

    /// Execute a zero-copy scatter-gather HTTP POST streaming `ContentAtomV1`
    /// slices directly out of `PROT_READ` slab memory under `transport::with_cancellation`.
    pub fn post_scatter_cancelable(
        agent: &ureq::Agent,
        url: &str,
        plan: &crate::backend::ScatterWirePlan<'_>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, String> {
        let req = agent
            .post(url)
            .header("content-type", "application/json")
            .header("accept-encoding", "identity");
        let mut resp =
            transport::send_scatter_plan(req, plan, cancelled).map_err(|e| e.to_string())?;
        transport::read_bytes(resp.body_mut(), 4 * 1024 * 1024, cancelled)
            .map_err(|e| e.to_string())
    }

    /// Best-effort Pi-v3 usage-ledger recording for a completed `/btw` request.
    #[allow(clippy::too_many_arguments)]
    pub fn record_btw_usage(
        ledger: &mut crate::usage_ledger::UsageLedger,
        session_id: &str,
        cwd: &std::path::Path,
        provider: &str,
        model: &str,
        started_ms: u64,
        completed_ms: u64,
        usage: crate::backend::Usage,
    ) -> bool {
        ledger.record_turn(&crate::usage_ledger::UsageTurnRecord {
            session_id,
            cwd,
            provider,
            model,
            started_ms,
            completed_ms,
            usage,
        })
    }
}
