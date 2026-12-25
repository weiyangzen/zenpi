//! Non-blocking per-host SSH keepalive watchdog, exponential-backoff
//! auto-reconnect state machine, and fail-closed `known_hosts` re-verification.
//!
//! Inherits `#![forbid(unsafe_code)]` from `src/ssh/mod.rs` and stays strictly
//! free of TUI imports or blocking sleeps so callers remain deterministic and
//! never stall local panes or healthy remote hosts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;

use crate::synergy::{ConnectionPhase, HostKeyChallenge};

use super::known_hosts::{HostKeyVerification, verify_host_key};
use super::transport::PresentedHostKey;
use super::{
    DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL, ResolvedHost, SshConfig,
};

pub const MAX_IN_FLIGHT_RECONNECTS: usize = 64;
pub const DEFAULT_INITIAL_BACKOFF_MS: u64 = 1_000;
pub const DEFAULT_MAX_BACKOFF_MS: u64 = 15_000;
pub const DEFAULT_BACKOFF_MULTIPLIER: u32 = 2;
const MAX_ALLOWED_JITTER_BPS: u16 = 5_000;

/// Deterministic jitter hook returning a signed factor in `-10_000..=10_000`.
pub trait JitterSource: Send {
    fn next_jitter_bps(&mut self, attempt: u32, base_delay_ms: u64) -> i32;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ZeroJitter;

impl JitterSource for ZeroJitter {
    fn next_jitter_bps(&mut self, _attempt: u32, _base_delay_ms: u64) -> i32 {
        0
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FixedJitter(pub i32);

impl JitterSource for FixedJitter {
    fn next_jitter_bps(&mut self, _attempt: u32, _base_delay_ms: u64) -> i32 {
        self.0.clamp(-10_000, 10_000)
    }
}

/// Per-host keepalive and exponential-backoff configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub initial_delay_ms: u64,
    pub max_delay_ms: u64,
    pub multiplier: u32,
    pub max_jitter_bps: u16,
    pub max_attempts: Option<u32>,
    pub server_alive_interval_ms: u64,
    pub server_alive_count_max: u32,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_delay_ms: DEFAULT_INITIAL_BACKOFF_MS,
            max_delay_ms: DEFAULT_MAX_BACKOFF_MS,
            multiplier: DEFAULT_BACKOFF_MULTIPLIER,
            max_jitter_bps: 0,
            max_attempts: None,
            server_alive_interval_ms: u64::from(DEFAULT_SERVER_ALIVE_INTERVAL) * 1_000,
            server_alive_count_max: DEFAULT_SERVER_ALIVE_COUNT_MAX,
        }
    }
}

impl ReconnectPolicy {
    /// Derive keepalive settings from a resolved OpenSSH config stanza while
    /// preserving the capped `1s -> 15s` reconnect backoff schedule.
    pub fn from_resolved_host(host: &ResolvedHost) -> Self {
        Self {
            server_alive_interval_ms: u64::from(host.server_alive_interval).saturating_mul(1_000),
            server_alive_count_max: if host.server_alive_interval == 0 {
                0
            } else {
                host.server_alive_count_max.max(1)
            },
            ..Self::default()
        }
    }

    pub fn with_jitter_bps(mut self, bps: u16) -> Self {
        self.max_jitter_bps = bps.min(MAX_ALLOWED_JITTER_BPS);
        self
    }

    /// Compute the unjittered capped exponential delay for 1-based `attempt`.
    pub fn base_delay_ms(&self, attempt: u32) -> u64 {
        let initial = self.initial_delay_ms.max(1);
        let cap = self.max_delay_ms.max(initial);
        let mult = u64::from(self.multiplier.max(1));
        let exp = attempt.saturating_sub(1);
        let mut delay = initial;
        for _ in 0..exp {
            if delay >= cap {
                return cap;
            }
            delay = delay.saturating_mul(mult).min(cap);
        }
        delay.min(cap)
    }

    /// Compute the jittered delay for 1-based `attempt`, never exceeding `max_delay_ms`.
    pub fn compute_delay_ms(&self, attempt: u32, jitter: &mut dyn JitterSource) -> u64 {
        let base = self.base_delay_ms(attempt);
        let cap = self.max_delay_ms.max(self.initial_delay_ms.max(1));
        let max_bps = self.max_jitter_bps.min(MAX_ALLOWED_JITTER_BPS);
        if max_bps == 0 {
            return base;
        }
        let max_delta = base.saturating_mul(u64::from(max_bps)) / 10_000;
        let factor = i64::from(jitter.next_jitter_bps(attempt, base).clamp(-10_000, 10_000));
        let delta = (i128::from(max_delta) * i128::from(factor)) / 10_000;
        let adjusted = i128::from(base).saturating_add(delta);
        adjusted.clamp(1, i128::from(cap)) as u64
    }
}

/// Bounded keepalive probe tracker detecting silent drops and half-open sockets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepaliveWatchdog {
    interval_ms: u64,
    count_max: u32,
    missed_probes: u32,
    last_ok_ms: u64,
    last_probe_sent_ms: Option<u64>,
    probe_in_flight: bool,
}

impl KeepaliveWatchdog {
    pub fn new(interval_ms: u64, count_max: u32, now_ms: u64) -> Self {
        Self {
            interval_ms,
            count_max: if interval_ms == 0 {
                0
            } else {
                count_max.max(1)
            },
            missed_probes: 0,
            last_ok_ms: now_ms,
            last_probe_sent_ms: None,
            probe_in_flight: false,
        }
    }

    pub fn missed_probes(&self) -> u32 {
        self.missed_probes
    }

    /// Returns `true` once missed probes reach `ServerAliveCountMax`.
    pub fn is_timed_out(&self) -> bool {
        self.interval_ms > 0 && self.missed_probes >= self.count_max
    }

    pub fn mark_probe_sent(&mut self, now_ms: u64) {
        if self.interval_ms == 0 {
            return;
        }
        self.probe_in_flight = true;
        self.last_probe_sent_ms = Some(now_ms);
    }

    /// Record a successful keepalive response and clear missed-probe debt.
    pub fn on_probe_ok(&mut self, now_ms: u64) {
        self.missed_probes = 0;
        self.last_ok_ms = now_ms;
        self.last_probe_sent_ms = None;
        self.probe_in_flight = false;
    }

    /// Record a failed probe; returns `true` when the link is declared dropped.
    pub fn on_probe_failed(&mut self, now_ms: u64) -> bool {
        self.probe_in_flight = false;
        self.last_probe_sent_ms = Some(now_ms);
        if self.interval_ms == 0 {
            return false;
        }
        self.missed_probes = self.missed_probes.saturating_add(1);
        self.is_timed_out()
    }

    pub fn poll_timeout(&mut self, now_ms: u64) -> bool {
        if self.interval_ms == 0 || self.is_timed_out() {
            return self.is_timed_out();
        }
        let anchor = self.last_probe_sent_ms.unwrap_or(self.last_ok_ms);
        let elapsed = now_ms.saturating_sub(anchor);
        if elapsed >= self.interval_ms {
            let intervals = (elapsed / self.interval_ms).min(u64::from(u32::MAX)) as u32;
            if self.probe_in_flight || self.missed_probes > 0 || intervals >= self.count_max {
                self.missed_probes = self.missed_probes.saturating_add(intervals);
                self.last_probe_sent_ms = Some(
                    anchor.saturating_add(u64::from(intervals).saturating_mul(self.interval_ms)),
                );
                self.probe_in_flight = false;
            }
        }
        self.is_timed_out()
    }
}

/// Non-blocking reconnect lifecycle state for a single remote host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectState {
    Healthy,
    Disconnected,
    BackingOff { attempt: u32, next_retry_ms: u64 },
    Reconnecting { attempt: u32 },
    MitmAlert { challenge: HostKeyChallenge },
    Cancelled,
}

impl ReconnectState {
    /// Project internal reconnect state onto transport-agnostic `ConnectionPhase`.
    pub fn to_connection_phase(&self) -> ConnectionPhase {
        match self {
            Self::Healthy => ConnectionPhase::Connected,
            Self::Disconnected | Self::Cancelled => ConnectionPhase::Disconnected,
            Self::BackingOff {
                attempt,
                next_retry_ms,
            } => ConnectionPhase::Reconnecting {
                attempt: *attempt,
                next_retry_ms: *next_retry_ms,
            },
            Self::Reconnecting { attempt } => ConnectionPhase::Reconnecting {
                attempt: *attempt,
                next_retry_ms: 0,
            },
            Self::MitmAlert { .. } => ConnectionPhase::HostKeyPrompt,
        }
    }

    pub fn is_halted_for_mitm(&self) -> bool {
        matches!(self, Self::MitmAlert { .. })
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::MitmAlert { .. } | Self::Cancelled)
    }
}

/// Immutable status snapshot safe to share across threads or publish upward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostReconnectSnapshot {
    pub host_id: String,
    pub phase: ConnectionPhase,
    pub state: ReconnectState,
    pub attempt: u32,
    pub missed_probes: u32,
    pub last_error: Option<String>,
}

/// Per-host disconnect detector and capped exponential-backoff state machine.
#[derive(Debug, Clone)]
pub struct HostReconnectMachine {
    host_id: String,
    policy: ReconnectPolicy,
    watchdog: KeepaliveWatchdog,
    state: ReconnectState,
    attempt: u32,
    last_error: Option<String>,
}

impl HostReconnectMachine {
    pub fn new(host_id: impl Into<String>, policy: ReconnectPolicy, now_ms: u64) -> Self {
        let watchdog = KeepaliveWatchdog::new(
            policy.server_alive_interval_ms,
            policy.server_alive_count_max,
            now_ms,
        );
        Self {
            host_id: host_id.into(),
            policy,
            watchdog,
            state: ReconnectState::Disconnected,
            attempt: 0,
            last_error: None,
        }
    }

    pub fn watchdog(&self) -> &KeepaliveWatchdog {
        &self.watchdog
    }

    pub fn watchdog_mut(&mut self) -> &mut KeepaliveWatchdog {
        &mut self.watchdog
    }

    pub fn state(&self) -> &ReconnectState {
        &self.state
    }

    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    pub fn connection_phase(&self) -> ConnectionPhase {
        self.state.to_connection_phase()
    }

    pub fn snapshot(&self) -> HostReconnectSnapshot {
        HostReconnectSnapshot {
            host_id: self.host_id.clone(),
            phase: self.connection_phase(),
            state: self.state.clone(),
            attempt: self.attempt,
            missed_probes: self.watchdog.missed_probes(),
            last_error: self.last_error.clone(),
        }
    }

    /// Mark connection healthy and reset attempt counter + watchdog.
    /// Fail-closed: refuses to leave `MitmAlert`.
    pub fn on_connected(&mut self, now_ms: u64) -> Result<(), HostKeyChallenge> {
        if let ReconnectState::MitmAlert { challenge } = &self.state {
            return Err(challenge.clone());
        }
        self.attempt = 0;
        self.last_error = None;
        self.watchdog.on_probe_ok(now_ms);
        self.state = ReconnectState::Healthy;
        Ok(())
    }

    /// Record a healthy keepalive response; ignored when halted or cancelled.
    pub fn on_probe_ok(&mut self, now_ms: u64) {
        if matches!(self.state, ReconnectState::Healthy) {
            self.watchdog.on_probe_ok(now_ms);
        }
    }

    pub fn on_probe_failed(
        &mut self,
        now_ms: u64,
        jitter: &mut dyn JitterSource,
    ) -> &ReconnectState {
        if self.state.is_terminal() {
            return &self.state;
        }
        match self.state {
            ReconnectState::Healthy if self.watchdog.on_probe_failed(now_ms) => {
                let n = self.watchdog.missed_probes();
                self.on_attempt_failed(
                    now_ms,
                    format!("keepalive timeout after {n} missed probes"),
                    jitter,
                );
            }
            ReconnectState::Healthy => {}
            _ => {
                self.on_attempt_failed(now_ms, "reconnect probe failed", jitter);
            }
        }
        &self.state
    }

    pub fn poll_watchdog(&mut self, now_ms: u64, jitter: &mut dyn JitterSource) -> &ReconnectState {
        if matches!(self.state, ReconnectState::Healthy) && self.watchdog.poll_timeout(now_ms) {
            let n = self.watchdog.missed_probes();
            self.on_attempt_failed(
                now_ms,
                format!("silent drop detected after {n} missed probes"),
                jitter,
            );
        }
        &self.state
    }

    /// Transition to `Disconnected` (preserving `MitmAlert` fail-closed).
    pub fn on_disconnect(&mut self, now_ms: u64, reason: impl Into<String>) -> &ReconnectState {
        if self.state.is_halted_for_mitm() {
            return &self.state;
        }
        self.watchdog.on_probe_ok(now_ms);
        self.last_error = Some(reason.into());
        self.state = ReconnectState::Disconnected;
        &self.state
    }

    /// Advance into `BackingOff` using capped exponential backoff + jitter.
    /// Refuses to schedule past `MitmAlert` or `Cancelled`.
    pub fn schedule_next_retry(
        &mut self,
        now_ms: u64,
        jitter: &mut dyn JitterSource,
    ) -> &ReconnectState {
        if self.state.is_terminal() {
            return &self.state;
        }
        let next = self.attempt.saturating_add(1);
        if self.policy.max_attempts.is_some_and(|max| next > max) {
            self.last_error = Some(format!("reconnect halted after {} attempts", self.attempt));
            self.state = ReconnectState::Cancelled;
            return &self.state;
        }
        let delay = self.policy.compute_delay_ms(next, jitter);
        self.attempt = next;
        self.state = ReconnectState::BackingOff {
            attempt: next,
            next_retry_ms: now_ms.saturating_add(delay),
        };
        &self.state
    }

    /// Record a non-MITM reconnect failure and advance to the next backoff slot.
    pub fn on_attempt_failed(
        &mut self,
        now_ms: u64,
        reason: impl Into<String>,
        jitter: &mut dyn JitterSource,
    ) -> &ReconnectState {
        if self.state.is_terminal() {
            return &self.state;
        }
        self.last_error = Some(reason.into());
        self.schedule_next_retry(now_ms, jitter)
    }

    /// Fail-closed MITM halt: stops auto-reconnect and refuses manual retries.
    pub fn on_attempt_mitm(&mut self, challenge: HostKeyChallenge) -> &ReconnectState {
        self.last_error = Some(format!(
            "MITM alert: host key changed or revoked for `{}`",
            challenge.host
        ));
        self.state = ReconnectState::MitmAlert { challenge };
        &self.state
    }

    /// Consume a due backoff window and transition into `Reconnecting`.
    pub fn begin_attempt(&mut self, now_ms: u64) -> Option<u32> {
        match self.state {
            ReconnectState::BackingOff {
                attempt,
                next_retry_ms,
            } if now_ms >= next_retry_ms => {
                self.state = ReconnectState::Reconnecting { attempt };
                Some(attempt)
            }
            _ => None,
        }
    }

    /// Trigger an immediate 1-key manual reconnect attempt.
    /// Fail-closed: refuses to retry past `MitmAlert`.
    pub fn trigger_retry(&mut self) -> Result<u32, HostKeyChallenge> {
        if let ReconnectState::MitmAlert { challenge } = &self.state {
            return Err(challenge.clone());
        }
        let attempt = self.attempt.saturating_add(1);
        self.attempt = attempt;
        self.last_error = None;
        self.state = ReconnectState::Reconnecting { attempt };
        Ok(attempt)
    }

    /// Cancel auto-reconnect. Preserves `MitmAlert` so security alerts cannot
    /// be silently cleared by cancellation.
    pub fn cancel(&mut self) -> &ReconnectState {
        if self.state.is_halted_for_mitm() {
            return &self.state;
        }
        self.state = ReconnectState::Cancelled;
        &self.state
    }
}

/// One intermediate `ProxyJump` hop verified fail-closed before probing or
/// establishing the final destination host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectJumpHop {
    pub hostname: String,
    pub port: u16,
    pub known_hosts_path: Option<PathBuf>,
}

/// Target metadata used for fail-closed `known_hosts` verification on reconnect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectTarget {
    pub host_id: String,
    pub hostname: String,
    pub port: u16,
    pub known_hosts_path: PathBuf,
    /// Ordered `ProxyJump` hops resolved consistently with `build_ssh_argv`.
    pub proxy_jump_hops: Vec<ReconnectJumpHop>,
}

impl ReconnectTarget {
    pub fn new(
        host_id: impl Into<String>,
        hostname: impl Into<String>,
        port: u16,
        known_hosts_path: PathBuf,
    ) -> Self {
        Self {
            host_id: host_id.into(),
            hostname: hostname.into(),
            port,
            known_hosts_path,
            proxy_jump_hops: Vec::new(),
        }
    }

    /// Derive a reconnect target from a resolved `~/.ssh/config` host.
    pub fn from_resolved_host(
        host_id: impl Into<String>,
        config: &SshConfig,
        resolved: &ResolvedHost,
        default_known_hosts: &Path,
    ) -> Result<Self, String> {
        let chain = config.resolve_jump_chain(resolved)?;
        let (final_host, jump_hops) = chain
            .split_last()
            .ok_or_else(|| "empty resolved SSH jump chain".to_owned())?;
        let kh = final_host
            .user_known_hosts_file
            .clone()
            .unwrap_or_else(|| default_known_hosts.to_path_buf());
        let hops = jump_hops
            .iter()
            .map(|h| ReconnectJumpHop {
                hostname: h.hostname.clone(),
                port: h.port,
                known_hosts_path: h.user_known_hosts_file.clone(),
            })
            .collect();
        Ok(Self {
            host_id: host_id.into(),
            hostname: final_host.hostname.clone(),
            port: final_host.port,
            known_hosts_path: kh,
            proxy_jump_hops: hops,
        })
    }
}

/// Pluggable synchronous dialer invoked for deterministic reconnect steps.
pub trait ReconnectDialer: Send {
    fn fetch_host_key(&mut self, host_id: &str) -> Result<PresentedHostKey, String>;
    fn establish(&mut self, host_id: &str) -> Result<(), String>;
    fn fetch_jump_host_key(
        &mut self,
        host_id: &str,
        _hop: &ReconnectJumpHop,
    ) -> Result<PresentedHostKey, String> {
        self.fetch_host_key(host_id)
    }
}

/// Thread-safe per-host dialer executed inside an isolated worker per host.
pub trait IsolatedReconnectDialer: Send + Sync + 'static {
    fn fetch_host_key(&self, target: &ReconnectTarget) -> Result<PresentedHostKey, String>;
    fn establish(&self, target: &ReconnectTarget) -> Result<(), String>;
    fn fetch_jump_host_key(
        &self,
        target: &ReconnectTarget,
        hop: &ReconnectJumpHop,
    ) -> Result<PresentedHostKey, String> {
        let kh = hop
            .known_hosts_path
            .clone()
            .unwrap_or_else(|| target.known_hosts_path.clone());
        self.fetch_host_key(&ReconnectTarget::new(
            &target.host_id,
            &hop.hostname,
            hop.port,
            kh,
        ))
    }
}

/// Structured outcome of a single non-blocking reconnect step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectAttemptOutcome {
    InProgress {
        attempt: u32,
    },
    Connected {
        attempt: u32,
        fingerprint_sha256: String,
    },
    HaltedMitm {
        challenge: HostKeyChallenge,
    },
    HaltedCancelled,
    HostKeyUnknown {
        challenge: HostKeyChallenge,
        next_retry_ms: u64,
    },
    RetryScheduled {
        attempt: u32,
        next_retry_ms: u64,
        reason: String,
    },
    NotDue,
}

#[derive(Debug)]
enum DialResult {
    Connected(String),
    Mitm(HostKeyChallenge),
    Unknown(HostKeyChallenge, bool),
    Failed(String),
}

#[derive(Debug)]
struct InFlightReconnect {
    attempt: u32,
    rx: mpsc::Receiver<DialResult>,
    handle: Option<thread::JoinHandle<()>>,
}

/// Multi-host non-blocking coordinator ensuring a slow, hanging, failed, or
/// MITM-halted host never stalls keepalive checks or reconnects for any other host.
#[derive(Debug, Default)]
pub struct ReconnectCoordinator {
    hosts: BTreeMap<String, HostReconnectMachine>,
    in_flight: BTreeMap<String, InFlightReconnect>,
}

impl ReconnectCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_host(
        &mut self,
        host_id: impl Into<String>,
        policy: ReconnectPolicy,
        now_ms: u64,
    ) {
        let host_id = host_id.into();
        self.hosts.insert(
            host_id.clone(),
            HostReconnectMachine::new(host_id, policy, now_ms),
        );
    }

    pub fn host(&self, host_id: &str) -> Option<&HostReconnectMachine> {
        self.hosts.get(host_id)
    }

    pub fn host_mut(&mut self, host_id: &str) -> Option<&mut HostReconnectMachine> {
        self.hosts.get_mut(host_id)
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    pub fn is_in_flight(&self, host_id: &str) -> bool {
        self.in_flight.contains_key(host_id)
    }

    /// Return immutable status snapshots for all tracked hosts in sorted order.
    pub fn summaries(&self) -> Vec<HostReconnectSnapshot> {
        self.hosts
            .values()
            .map(HostReconnectMachine::snapshot)
            .collect()
    }

    fn prepare_attempt(
        &mut self,
        host_id: &str,
        now_ms: u64,
        manual_retry: bool,
        check_capacity: bool,
    ) -> Result<u32, ReconnectAttemptOutcome> {
        use ReconnectAttemptOutcome as Out;
        let machine = self.hosts.get_mut(host_id).ok_or(Out::NotDue)?;
        if let ReconnectState::MitmAlert { challenge } = machine.state() {
            return Err(Out::HaltedMitm {
                challenge: challenge.clone(),
            });
        }
        if let Some(w) = self.in_flight.get(host_id) {
            return Err(Out::InProgress { attempt: w.attempt });
        }
        if check_capacity && self.in_flight.len() >= MAX_IN_FLIGHT_RECONNECTS {
            return Err(Out::NotDue);
        }
        if manual_retry {
            return machine
                .trigger_retry()
                .map_err(|challenge| Out::HaltedMitm { challenge });
        }
        machine.begin_attempt(now_ms).ok_or_else(|| {
            if matches!(machine.state(), ReconnectState::Cancelled) {
                Out::HaltedCancelled
            } else {
                Out::NotDue
            }
        })
    }

    /// Non-blocking dispatch: launch an isolated per-host worker for `target`.
    pub fn dispatch_host_reconnect(
        &mut self,
        target: &ReconnectTarget,
        now_ms: u64,
        manual_retry: bool,
        dialer: Arc<dyn IsolatedReconnectDialer>,
    ) -> ReconnectAttemptOutcome {
        let attempt = match self.prepare_attempt(&target.host_id, now_ms, manual_retry, true) {
            Ok(n) => n,
            Err(early) => return early,
        };
        let (tx, rx) = mpsc::channel();
        let target_clone = target.clone();
        let suffix: String = target
            .host_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(24)
            .collect();
        match thread::Builder::new()
            .name(format!("zenpi-ssh-reconn-{suffix}"))
            .spawn(move || {
                let mut backend = DialerRef::Isolated(dialer.as_ref(), &target_clone);
                let _ = tx.send(run_verified_dial(&target_clone, &mut backend));
            }) {
            Ok(handle) => {
                self.in_flight.insert(
                    target.host_id.clone(),
                    InFlightReconnect {
                        attempt,
                        rx,
                        handle: Some(handle),
                    },
                );
                ReconnectAttemptOutcome::InProgress { attempt }
            }
            Err(err) => {
                let Some(machine) = self.hosts.get_mut(&target.host_id) else {
                    return ReconnectAttemptOutcome::NotDue;
                };
                schedule_failure(
                    machine,
                    now_ms,
                    format!("reconnect worker spawn failed: {err}"),
                    &mut ZeroJitter,
                )
            }
        }
    }

    pub fn dispatch_all_due(
        &mut self,
        targets: &[ReconnectTarget],
        now_ms: u64,
        dialer: Arc<dyn IsolatedReconnectDialer>,
    ) -> Vec<(String, ReconnectAttemptOutcome)> {
        targets
            .iter()
            .map(|t| {
                (
                    t.host_id.clone(),
                    self.dispatch_host_reconnect(t, now_ms, false, Arc::clone(&dialer)),
                )
            })
            .collect()
    }

    /// Non-blocking poll reaping finished per-host reconnect workers.
    pub fn poll_completed(
        &mut self,
        now_ms: u64,
        jitter: &mut dyn JitterSource,
    ) -> Vec<(String, ReconnectAttemptOutcome)> {
        let ready: Vec<_> = self
            .in_flight
            .iter()
            .filter_map(|(id, w)| match w.rx.try_recv() {
                Ok(res) => Some((id.clone(), w.attempt, res)),
                Err(mpsc::TryRecvError::Disconnected) => Some((
                    id.clone(),
                    w.attempt,
                    DialResult::Failed("reconnect worker terminated unexpectedly".to_owned()),
                )),
                Err(mpsc::TryRecvError::Empty) => None,
            })
            .collect();
        ready
            .into_iter()
            .filter_map(|(id, attempt, result)| {
                if let Some(mut w) = self.in_flight.remove(&id)
                    && let Some(h) = w.handle.take()
                {
                    let _ = h.join();
                }
                let machine = self.hosts.get_mut(&id)?;
                Some((
                    id,
                    apply_dial_result(machine, attempt, now_ms, result, jitter),
                ))
            })
            .collect()
    }

    /// Execute one synchronous reconnect step, re-verifying every `ProxyJump` hop and target.
    pub fn step_host_reconnect(
        &mut self,
        target: &ReconnectTarget,
        now_ms: u64,
        manual_retry: bool,
        jitter: &mut dyn JitterSource,
        dialer: &mut dyn ReconnectDialer,
    ) -> ReconnectAttemptOutcome {
        let attempt = match self.prepare_attempt(&target.host_id, now_ms, manual_retry, false) {
            Ok(n) => n,
            Err(early) => return early,
        };
        let result = run_verified_dial(target, &mut DialerRef::Sync(dialer, &target.host_id));
        self.hosts
            .get_mut(&target.host_id)
            .map_or(ReconnectAttemptOutcome::NotDue, |m| {
                apply_dial_result(m, attempt, now_ms, result, jitter)
            })
    }

    /// Independently step every due target synchronously (deterministic test hook).
    pub fn step_all_due(
        &mut self,
        targets: &[ReconnectTarget],
        now_ms: u64,
        jitter: &mut dyn JitterSource,
        dialer: &mut dyn ReconnectDialer,
    ) -> Vec<(String, ReconnectAttemptOutcome)> {
        targets
            .iter()
            .map(|t| {
                (
                    t.host_id.clone(),
                    self.step_host_reconnect(t, now_ms, false, jitter, dialer),
                )
            })
            .collect()
    }
}

enum DialerRef<'a> {
    Sync(&'a mut dyn ReconnectDialer, &'a str),
    Isolated(&'a dyn IsolatedReconnectDialer, &'a ReconnectTarget),
}

fn verify_presented_key(
    kh_path: &Path,
    hostname: &str,
    port: u16,
    key: &PresentedHostKey,
    is_jump: bool,
) -> Result<String, DialResult> {
    match verify_host_key(kh_path, hostname, port, &key.key_type, &key.key_blob) {
        Ok(HostKeyVerification::Verified { fingerprint_sha256 }) => Ok(fingerprint_sha256),
        Ok(HostKeyVerification::Mismatch(c) | HostKeyVerification::Revoked(c)) => {
            Err(DialResult::Mitm(c))
        }
        Ok(HostKeyVerification::Unknown(c)) => Err(DialResult::Unknown(c, is_jump)),
        Err(err) => {
            let ctx = if is_jump {
                "jump hop known_hosts"
            } else {
                "known_hosts"
            };
            Err(DialResult::Failed(format!(
                "{ctx} verification error: {err}"
            )))
        }
    }
}

fn run_verified_dial(target: &ReconnectTarget, backend: &mut DialerRef<'_>) -> DialResult {
    match run_verified_dial_inner(target, backend) {
        Ok(fp) => DialResult::Connected(fp),
        Err(stop) => stop,
    }
}

fn run_verified_dial_inner(
    target: &ReconnectTarget,
    backend: &mut DialerRef<'_>,
) -> Result<String, DialResult> {
    for hop in &target.proxy_jump_hops {
        let key = match backend {
            DialerRef::Sync(d, id) => d.fetch_jump_host_key(id, hop),
            DialerRef::Isolated(d, t) => d.fetch_jump_host_key(t, hop),
        }
        .map_err(DialResult::Failed)?;
        let kh = hop
            .known_hosts_path
            .as_deref()
            .unwrap_or(&target.known_hosts_path);
        verify_presented_key(kh, &hop.hostname, hop.port, &key, true)?;
    }
    let key = match backend {
        DialerRef::Sync(d, id) => d.fetch_host_key(id),
        DialerRef::Isolated(d, t) => d.fetch_host_key(t),
    }
    .map_err(DialResult::Failed)?;
    let fp = verify_presented_key(
        &target.known_hosts_path,
        &target.hostname,
        target.port,
        &key,
        false,
    )?;
    match backend {
        DialerRef::Sync(d, id) => d.establish(id),
        DialerRef::Isolated(d, t) => d.establish(t),
    }
    .map_err(DialResult::Failed)?;
    Ok(fp)
}

fn apply_dial_result(
    machine: &mut HostReconnectMachine,
    attempt: u32,
    now_ms: u64,
    result: DialResult,
    jitter: &mut dyn JitterSource,
) -> ReconnectAttemptOutcome {
    match result {
        DialResult::Mitm(challenge) => {
            machine.on_attempt_mitm(challenge.clone());
            ReconnectAttemptOutcome::HaltedMitm { challenge }
        }
        _ if matches!(machine.state(), ReconnectState::Cancelled) => {
            ReconnectAttemptOutcome::HaltedCancelled
        }
        DialResult::Connected(fingerprint_sha256) => match machine.on_connected(now_ms) {
            Ok(()) => ReconnectAttemptOutcome::Connected {
                attempt,
                fingerprint_sha256,
            },
            Err(challenge) => ReconnectAttemptOutcome::HaltedMitm { challenge },
        },
        DialResult::Unknown(challenge, is_jump) => {
            let kind = if is_jump { "jump host" } else { "host" };
            let reason = format!(
                "unknown {kind} key for `{}` during reconnect",
                challenge.host
            );
            machine.on_attempt_failed(now_ms, reason, jitter);
            let next_retry_ms = match machine.state() {
                ReconnectState::BackingOff { next_retry_ms, .. } => *next_retry_ms,
                _ => now_ms,
            };
            ReconnectAttemptOutcome::HostKeyUnknown {
                challenge,
                next_retry_ms,
            }
        }
        DialResult::Failed(reason) => schedule_failure(machine, now_ms, reason, jitter),
    }
}

fn schedule_failure(
    machine: &mut HostReconnectMachine,
    now_ms: u64,
    reason: String,
    jitter: &mut dyn JitterSource,
) -> ReconnectAttemptOutcome {
    machine.on_attempt_failed(now_ms, reason.clone(), jitter);
    match machine.state() {
        ReconnectState::BackingOff {
            attempt,
            next_retry_ms,
        } => ReconnectAttemptOutcome::RetryScheduled {
            attempt: *attempt,
            next_retry_ms: *next_retry_ms,
            reason,
        },
        ReconnectState::Cancelled => ReconnectAttemptOutcome::HaltedCancelled,
        ReconnectState::MitmAlert { challenge } => ReconnectAttemptOutcome::HaltedMitm {
            challenge: challenge.clone(),
        },
        _ => ReconnectAttemptOutcome::NotDue,
    }
}
