//! Non-blocking per-host SSH keepalive watchdog, exponential-backoff
//! auto-reconnect state machine, and fail-closed `known_hosts` re-verification.
//!
//! Inherits `#![forbid(unsafe_code)]` from `src/ssh/mod.rs` and stays strictly
//! free of TUI imports or blocking sleeps so callers remain deterministic and
//! never stall local panes or healthy remote hosts.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::synergy::{ConnectionPhase, HostKeyChallenge};

use super::known_hosts::{HostKeyVerification, verify_host_key};
use super::transport::PresentedHostKey;
use super::{DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL, ResolvedHost};

/// Default exponential-backoff schedule in milliseconds:
/// `1s -> 2s -> 4s -> 8s -> 15s` (capped at `15s`).
pub const DEFAULT_BACKOFF_SCHEDULE_MS: &[u64] = &[1_000, 2_000, 4_000, 8_000, 15_000];
pub const DEFAULT_INITIAL_BACKOFF_MS: u64 = 1_000;
pub const DEFAULT_MAX_BACKOFF_MS: u64 = 15_000;
pub const DEFAULT_BACKOFF_MULTIPLIER: u32 = 2;
/// Maximum symmetric jitter amplitude expressed in basis points (`20%`).
pub const DEFAULT_MAX_JITTER_BPS: u16 = 2_000;
const MAX_ALLOWED_JITTER_BPS: u16 = 5_000;

/// Deterministic jitter hook allowing production callers to plug in bounded
/// randomness while tests inject exact reproducible offsets without sleeping.
pub trait JitterSource: Send {
    /// Return a signed factor in `-10_000..=10_000` scaling `max_jitter_bps`.
    fn next_jitter_bps(&mut self, attempt: u32, base_delay_ms: u64) -> i32;
}

/// Zero-jitter source producing exact schedule delays (`1s, 2s, 4s, 8s, 15s`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ZeroJitter;

impl JitterSource for ZeroJitter {
    fn next_jitter_bps(&mut self, _attempt: u32, _base_delay_ms: u64) -> i32 {
        0
    }
}

/// Fixed deterministic jitter factor in `-10_000..=10_000`.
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
    /// Symmetric jitter bound in basis points of the base delay (`0..=5_000`).
    pub max_jitter_bps: u16,
    /// Optional cap on consecutive retry attempts (`None` = retry until halted).
    pub max_attempts: Option<u32>,
    /// Keepalive probe interval (`0` disables watchdog timeout).
    pub server_alive_interval_ms: u64,
    /// Missed probes tolerated before declaring a silent network drop.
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

    pub fn with_max_attempts(mut self, max_attempts: Option<u32>) -> Self {
        self.max_attempts = max_attempts;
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
        if adjusted <= 1 {
            1.min(cap)
        } else if adjusted >= i128::from(cap) {
            cap
        } else {
            adjusted as u64
        }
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

    pub fn from_policy(policy: &ReconnectPolicy, now_ms: u64) -> Self {
        Self::new(
            policy.server_alive_interval_ms,
            policy.server_alive_count_max,
            now_ms,
        )
    }

    pub fn interval_ms(&self) -> u64 {
        self.interval_ms
    }

    pub fn count_max(&self) -> u32 {
        self.count_max
    }

    pub fn missed_probes(&self) -> u32 {
        self.missed_probes
    }

    pub fn probe_in_flight(&self) -> bool {
        self.probe_in_flight
    }

    /// Returns `true` once missed probes reach `ServerAliveCountMax`.
    pub fn is_timed_out(&self) -> bool {
        self.interval_ms > 0 && self.missed_probes >= self.count_max
    }

    /// Returns `true` when callers should dispatch a new non-blocking probe.
    pub fn should_send_probe(&self, now_ms: u64) -> bool {
        if self.interval_ms == 0 || self.is_timed_out() || self.probe_in_flight {
            return false;
        }
        let anchor = self.last_probe_sent_ms.unwrap_or(self.last_ok_ms);
        now_ms.saturating_sub(anchor) >= self.interval_ms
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

    /// Advance silent timeout detection against `now_ms`, catching half-open
    /// sockets that neither acknowledge nor RST in-flight keepalive probes.
    /// Handles both incremental ticks and jump-ahead deterministic clocks.
    pub fn poll_timeout(&mut self, now_ms: u64) -> bool {
        if self.interval_ms == 0 {
            return false;
        }
        if self.is_timed_out() {
            return true;
        }
        let anchor = self.last_probe_sent_ms.unwrap_or(self.last_ok_ms);
        let elapsed = now_ms.saturating_sub(anchor);
        if elapsed < self.interval_ms {
            return false;
        }
        let intervals = (elapsed / self.interval_ms).min(u64::from(u32::MAX)) as u32;
        if self.probe_in_flight || self.missed_probes > 0 || intervals >= self.count_max {
            self.missed_probes = self.missed_probes.saturating_add(intervals);
            self.last_probe_sent_ms =
                Some(anchor.saturating_add(u64::from(intervals).saturating_mul(self.interval_ms)));
            self.probe_in_flight = false;
        }
        self.is_timed_out()
    }

    pub fn reset(&mut self, now_ms: u64) {
        self.on_probe_ok(now_ms);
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
        let watchdog = KeepaliveWatchdog::from_policy(&policy, now_ms);
        Self {
            host_id: host_id.into(),
            policy,
            watchdog,
            state: ReconnectState::Disconnected,
            attempt: 0,
            last_error: None,
        }
    }

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn policy(&self) -> &ReconnectPolicy {
        &self.policy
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

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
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

    pub fn is_due(&self, now_ms: u64) -> bool {
        matches!(
            self.state,
            ReconnectState::BackingOff { next_retry_ms, .. } if now_ms >= next_retry_ms
        )
    }

    /// Mark connection healthy and reset attempt counter + watchdog.
    /// Fail-closed: refuses to leave `MitmAlert`.
    pub fn on_connected(&mut self, now_ms: u64) -> Result<(), HostKeyChallenge> {
        if let ReconnectState::MitmAlert { challenge } = &self.state {
            return Err(challenge.clone());
        }
        self.attempt = 0;
        self.last_error = None;
        self.watchdog.reset(now_ms);
        self.state = ReconnectState::Healthy;
        Ok(())
    }

    /// Record a healthy keepalive response; ignored when halted or cancelled.
    pub fn on_probe_ok(&mut self, now_ms: u64) {
        if matches!(self.state, ReconnectState::Healthy) {
            self.watchdog.on_probe_ok(now_ms);
        }
    }

    /// Record a missed keepalive probe or failed reconnect probe.
    /// When `Healthy`, stays `Healthy` until `ServerAliveCountMax` misses occur,
    /// then immediately schedules exponential backoff.
    pub fn on_probe_failed(
        &mut self,
        now_ms: u64,
        jitter: &mut dyn JitterSource,
    ) -> &ReconnectState {
        if self.state.is_terminal() {
            return &self.state;
        }
        match self.state {
            ReconnectState::Healthy => {
                if self.watchdog.on_probe_failed(now_ms) {
                    self.last_error = Some(format!(
                        "keepalive timeout after {} missed probes",
                        self.watchdog.missed_probes()
                    ));
                    self.schedule_next_retry(now_ms, jitter);
                }
            }
            ReconnectState::Disconnected
            | ReconnectState::BackingOff { .. }
            | ReconnectState::Reconnecting { .. } => {
                self.last_error = Some("reconnect probe failed".to_owned());
                self.schedule_next_retry(now_ms, jitter);
            }
            ReconnectState::MitmAlert { .. } | ReconnectState::Cancelled => {}
        }
        &self.state
    }

    /// Poll silent keepalive timeout against `now_ms`.
    pub fn poll_watchdog(&mut self, now_ms: u64, jitter: &mut dyn JitterSource) -> &ReconnectState {
        if matches!(self.state, ReconnectState::Healthy) && self.watchdog.poll_timeout(now_ms) {
            self.last_error = Some(format!(
                "silent drop detected after {} missed probes",
                self.watchdog.missed_probes()
            ));
            self.schedule_next_retry(now_ms, jitter);
        }
        &self.state
    }

    /// Transition to `Disconnected` (preserving `MitmAlert` fail-closed).
    pub fn on_disconnect(&mut self, now_ms: u64, reason: impl Into<String>) -> &ReconnectState {
        if self.state.is_halted_for_mitm() {
            return &self.state;
        }
        self.watchdog.reset(now_ms);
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
        let next_attempt = self.attempt.saturating_add(1);
        if self
            .policy
            .max_attempts
            .is_some_and(|max| next_attempt > max)
        {
            self.last_error = Some(format!("reconnect halted after {} attempts", self.attempt));
            self.state = ReconnectState::Cancelled;
            return &self.state;
        }
        let delay_ms = self.policy.compute_delay_ms(next_attempt, jitter);
        self.attempt = next_attempt;
        self.state = ReconnectState::BackingOff {
            attempt: next_attempt,
            next_retry_ms: now_ms.saturating_add(delay_ms),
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

/// Target metadata used for fail-closed `known_hosts` verification on reconnect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectTarget {
    pub host_id: String,
    pub hostname: String,
    pub port: u16,
    pub known_hosts_path: PathBuf,
}

/// Pluggable dialer invoked only for non-halted hosts during reconnect steps.
pub trait ReconnectDialer: Send {
    fn fetch_host_key(&mut self, host_id: &str) -> Result<PresentedHostKey, String>;
    fn establish(&mut self, host_id: &str) -> Result<(), String>;
}

/// Structured outcome of a single non-blocking reconnect step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectAttemptOutcome {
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

/// Multi-host non-blocking coordinator ensuring a failure or MITM halt on one
/// host never stalls keepalive checks or reconnects for any other host.
#[derive(Debug, Default)]
pub struct ReconnectCoordinator {
    hosts: BTreeMap<String, HostReconnectMachine>,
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

    /// Return immutable status snapshots for all tracked hosts in sorted order.
    pub fn summaries(&self) -> Vec<HostReconnectSnapshot> {
        self.hosts
            .values()
            .map(HostReconnectMachine::snapshot)
            .collect()
    }

    /// Execute one non-blocking reconnect step for `target`, mandatorily
    /// re-verifying `known_hosts` before invoking `dialer.establish`.
    pub fn step_host_reconnect(
        &mut self,
        target: &ReconnectTarget,
        now_ms: u64,
        manual_retry: bool,
        jitter: &mut dyn JitterSource,
        dialer: &mut dyn ReconnectDialer,
    ) -> ReconnectAttemptOutcome {
        let Some(machine) = self.hosts.get_mut(&target.host_id) else {
            return ReconnectAttemptOutcome::NotDue;
        };

        // Fail-closed: never probe or dial past an active MITM alert.
        if let ReconnectState::MitmAlert { challenge } = machine.state() {
            return ReconnectAttemptOutcome::HaltedMitm {
                challenge: challenge.clone(),
            };
        }

        let attempt = if manual_retry {
            match machine.trigger_retry() {
                Ok(n) => n,
                Err(challenge) => {
                    return ReconnectAttemptOutcome::HaltedMitm { challenge };
                }
            }
        } else {
            match machine.begin_attempt(now_ms) {
                Some(n) => n,
                None => {
                    return if matches!(machine.state(), ReconnectState::Cancelled) {
                        ReconnectAttemptOutcome::HaltedCancelled
                    } else {
                        ReconnectAttemptOutcome::NotDue
                    };
                }
            }
        };

        let presented = match dialer.fetch_host_key(&target.host_id) {
            Ok(key) => key,
            Err(reason) => {
                return schedule_failure(machine, now_ms, reason, jitter);
            }
        };

        let verification = match verify_host_key(
            &target.known_hosts_path,
            &target.hostname,
            target.port,
            &presented.key_type,
            &presented.key_blob,
        ) {
            Ok(res) => res,
            Err(err) => {
                return schedule_failure(
                    machine,
                    now_ms,
                    format!("known_hosts verification error: {err}"),
                    jitter,
                );
            }
        };

        match verification {
            HostKeyVerification::Mismatch(challenge) | HostKeyVerification::Revoked(challenge) => {
                machine.on_attempt_mitm(challenge.clone());
                ReconnectAttemptOutcome::HaltedMitm { challenge }
            }
            HostKeyVerification::Unknown(challenge) => {
                // Never auto-trust an unpinned key during auto-reconnect.
                machine.on_attempt_failed(
                    now_ms,
                    format!("unknown host key for `{}` during reconnect", challenge.host),
                    jitter,
                );
                let next_retry_ms = match machine.state() {
                    ReconnectState::BackingOff { next_retry_ms, .. } => *next_retry_ms,
                    _ => now_ms,
                };
                ReconnectAttemptOutcome::HostKeyUnknown {
                    challenge,
                    next_retry_ms,
                }
            }
            HostKeyVerification::Verified { fingerprint_sha256 } => {
                match dialer.establish(&target.host_id) {
                    Ok(()) => {
                        if let Err(challenge) = machine.on_connected(now_ms) {
                            return ReconnectAttemptOutcome::HaltedMitm { challenge };
                        }
                        ReconnectAttemptOutcome::Connected {
                            attempt,
                            fingerprint_sha256,
                        }
                    }
                    Err(reason) => schedule_failure(machine, now_ms, reason, jitter),
                }
            }
        }
    }

    /// Independently step every due target without letting one host block others.
    pub fn step_all_due(
        &mut self,
        targets: &[ReconnectTarget],
        now_ms: u64,
        jitter: &mut dyn JitterSource,
        dialer: &mut dyn ReconnectDialer,
    ) -> Vec<(String, ReconnectAttemptOutcome)> {
        let mut outcomes = Vec::with_capacity(targets.len());
        for target in targets {
            let outcome = self.step_host_reconnect(target, now_ms, false, jitter, dialer);
            outcomes.push((target.host_id.clone(), outcome));
        }
        outcomes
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
