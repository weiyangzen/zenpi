//! Transport reconnect WAL, request-ID deduplication ledger, and cursor replay.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{self, Write},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{HeadlessError, MAX_REPLAY_EVENTS, MAX_REPLAY_TERMINAL_BYTES, MAX_REPLAY_TERMINALS};
use crate::{
    project_workspace::ProjectContext,
    protocol::{Command, StdioRequest, StdioResponse, encode_line},
    session::{ReconnectJournal, SessionStore},
};

#[derive(Debug, Clone)]
pub(super) struct TerminalRecord {
    pub(super) fingerprint: String,
    pub(super) line: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestIdAdmission {
    New,
    Replay,
    InFlightSame,
    Conflict,
    UnknownOutcome,
    ReplayExpired,
    LedgerFull,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ReconnectEntry {
    Owner {
        epoch: u64,
    },
    Reserved {
        id: String,
        fingerprint: String,
    },
    Released {
        id: String,
    },
    Terminal {
        id: String,
        fingerprint: String,
        line: String,
    },
    Event {
        sequence: u64,
        line: String,
    },
    Acknowledged {
        next_sequence: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReplayReport {
    pub(super) first_available: Option<u64>,
    pub(super) last_available: Option<u64>,
    pub(super) replayed: usize,
    pub(super) gap: bool,
}

#[derive(Default)]
pub(super) struct ReplayState {
    pub(super) emission_project: Option<ProjectContext>,
    pub(super) request_projects: HashMap<String, ProjectContext>,
    pub(super) events: std::collections::VecDeque<(u64, String)>,
    pub(super) terminals: HashMap<String, TerminalRecord>,
    pub(super) terminal_order: VecDeque<String>,
    pub(super) terminal_bytes: usize,
    pub(super) event_bytes: usize,
    /// Fingerprints reserved by admitted requests that have not reached a
    /// terminal response yet. Keeping this separate from `terminals` makes
    /// in-flight retries deterministic and side-effect free.
    pub(super) in_flight: HashMap<String, String>,
    /// The first sequence no longer retained after FIFO eviction.
    pub(super) replay_floor: Option<u64>,
    pub(super) journal: Option<ReconnectJournal>,
    pub(super) completed: HashMap<String, String>,
    /// FIFO of `completed` ids so the ledger stays bounded (ZE-303).
    pub(super) completed_order: VecDeque<String>,
    /// WAL size right after the last compaction; the next one waits until the
    /// file doubles so live state near the threshold cannot rewrite per append.
    pub(super) compacted_bytes: u64,
    pub(super) unknown: HashMap<String, String>,
    pub(super) owner_epoch: u64,
    pub(super) next_sequence: u64,
    pub(super) acknowledged: u64,
    pub(super) event_format: super::slim::EventFormat,
}

/// WAL size that triggers an online rewrite (ZE-303). `ZENPI_WAL_COMPACT_BYTES`
/// overrides it (read once), mainly so tests can exercise compaction.
fn wal_compact_threshold() -> u64 {
    static THRESHOLD: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *THRESHOLD.get_or_init(|| {
        std::env::var("ZENPI_WAL_COMPACT_BYTES")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .filter(|bytes| *bytes >= 4096)
            .unwrap_or(32 * 1024 * 1024)
    })
}

/// Open the transport WAL, retrying the transient `EWOULDBLOCK` that a forked
/// child can leave behind when it briefly inherits the owning descriptor
/// across `exec`. A genuine second owner still fails after the bounded budget.
fn open_reconnect_journal(
    session: &SessionStore,
) -> Result<(ReconnectJournal, Vec<serde_json::Value>), HeadlessError> {
    const MAX_ATTEMPTS: usize = 64;
    let mut delay = Duration::from_millis(1);
    for attempt in 0..MAX_ATTEMPTS {
        match ReconnectJournal::open(session) {
            Ok(opened) => return Ok(opened),
            Err(crate::session::SessionError::Locked) if attempt + 1 < MAX_ATTEMPTS => {
                thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(8));
            }
            Err(error) => return Err(error.into()),
        }
    }
    unreachable!("bounded retry loop always returns on its final attempt")
}

impl ReplayState {
    pub(super) fn project_response(&self, mut response: StdioResponse) -> StdioResponse {
        if response.schema_version == 2 {
            response.project = response
                .id
                .as_ref()
                .and_then(|id| self.request_projects.get(id).cloned())
                .or_else(|| self.emission_project.clone());
        }
        response
    }
    pub(super) fn open(session: &SessionStore) -> Result<Self, HeadlessError> {
        let mut state = Self::open_unseeded(session)?;
        for event in session
            .events()
            .iter()
            .filter(|event| event["type"] == "session_new_transition")
        {
            let Some(id) = event["request_id"].as_str() else {
                continue;
            };
            let Some(fingerprint) = event["fingerprint"].as_str() else {
                continue;
            };
            if state.completed.contains_key(id) {
                continue;
            }
            let version = event["version"].as_u64().unwrap_or(1) as u16;
            let mut response =
                StdioResponse::success(Some(id.to_owned()), "new", Some(event["data"].clone()))
                    .for_version(version);
            if version == 2 {
                response.project = Some(serde_json::from_value(event["project"].clone())?);
            }
            state.unknown.remove(id);
            state
                .in_flight
                .insert(id.to_owned(), fingerprint.to_owned());
            state.remember_terminal(id.to_owned(), encode_line(&response)?)?;
        }
        Ok(state)
    }

    pub(super) fn open_unseeded(session: &SessionStore) -> Result<Self, HeadlessError> {
        let (journal, entries) = open_reconnect_journal(session)?;
        let mut state = Self::default();
        for entry in entries {
            match serde_json::from_value::<ReconnectEntry>(entry)? {
                ReconnectEntry::Owner { epoch } => state.owner_epoch = epoch,
                ReconnectEntry::Reserved { id, fingerprint } => {
                    state.in_flight.insert(id, fingerprint);
                }
                ReconnectEntry::Released { id } => {
                    state.in_flight.remove(&id);
                }
                ReconnectEntry::Terminal {
                    id,
                    fingerprint,
                    line,
                } => {
                    state.in_flight.insert(id.clone(), fingerprint);
                    state.cache_terminal(id, line);
                }
                ReconnectEntry::Event { sequence, line } => state.cache_event(sequence, line),
                ReconnectEntry::Acknowledged { next_sequence } => {
                    state.acknowledged = next_sequence
                }
            };
        }
        state.unknown = std::mem::take(&mut state.in_flight);
        state.owner_epoch = state
            .owner_epoch
            .checked_add(1)
            .ok_or_else(|| io::Error::other("reconnect owner epoch exhausted"))?;
        state.journal = Some(journal);
        state.persist(ReconnectEntry::Owner {
            epoch: state.owner_epoch,
        })?;
        state.compact_if_large()?;
        Ok(state)
    }

    pub(super) fn persist(&mut self, entry: ReconnectEntry) -> Result<(), HeadlessError> {
        if let Some(journal) = &mut self.journal {
            journal.append(serde_json::to_value(entry)?)?;
        }
        self.compact_if_large()
    }

    /// Replayable stream events are written without fsync (redis AOF style):
    /// the next durable commit flushes them, so a crash can only lose events
    /// after the last reservation/terminal/ack, never an accepted outcome.
    pub(super) fn persist_buffered(&mut self, entry: ReconnectEntry) -> Result<(), HeadlessError> {
        if let Some(journal) = &mut self.journal {
            journal.append_buffered(serde_json::to_value(entry)?)?;
        }
        self.compact_if_large()
    }

    /// ZE-303: rewrite the WAL from the retained in-memory state once it
    /// grows past the threshold, so a long-lived host never hits the cap.
    pub(super) fn compact_if_large(&mut self) -> Result<(), HeadlessError> {
        if self.journal.as_ref().is_none_or(|journal| {
            journal.bytes() <= wal_compact_threshold().max(self.compacted_bytes.saturating_mul(2))
        }) {
            return Ok(());
        }
        let mut entries = vec![serde_json::to_value(ReconnectEntry::Owner {
            epoch: self.owner_epoch,
        })?];
        for id in &self.terminal_order {
            if let Some(record) = self.terminals.get(id) {
                entries.push(serde_json::to_value(ReconnectEntry::Terminal {
                    id: id.clone(),
                    fingerprint: record.fingerprint.clone(),
                    line: record.line.clone(),
                })?);
            }
        }
        for (id, fingerprint) in self.in_flight.iter().chain(self.unknown.iter()) {
            entries.push(serde_json::to_value(ReconnectEntry::Reserved {
                id: id.clone(),
                fingerprint: fingerprint.clone(),
            })?);
        }
        for (sequence, line) in &self.events {
            entries.push(serde_json::to_value(ReconnectEntry::Event {
                sequence: *sequence,
                line: line.clone(),
            })?);
        }
        entries.push(serde_json::to_value(ReconnectEntry::Acknowledged {
            next_sequence: self.acknowledged,
        })?);
        if let Some(journal) = &mut self.journal {
            journal.rewrite(entries)?;
            self.compacted_bytes = journal.bytes();
        }
        Ok(())
    }

    /// Release the file lock for a clean transport owner. The WAL remains
    /// durable so a later reconnect can replay terminal events.
    pub(super) fn close(&mut self) -> Result<(), HeadlessError> {
        let Some(journal) = self.journal.take() else {
            return Ok(());
        };
        drop(journal);
        Ok(())
    }

    pub(super) fn remember_event(
        &mut self,
        sequence: u64,
        line: String,
    ) -> Result<(), HeadlessError> {
        self.persist_buffered(ReconnectEntry::Event {
            sequence,
            line: line.clone(),
        })?;
        self.cache_event(sequence, line);
        Ok(())
    }

    pub(super) fn cache_event(&mut self, sequence: u64, line: String) {
        const MAX_REPLAY_BYTES: usize = 16 * 1024 * 1024;
        if self.replay_floor.is_some_and(|floor| sequence < floor) {
            return;
        }
        self.next_sequence = self.next_sequence.max(sequence.saturating_add(1));
        if self.events.back().is_none_or(|(last, _)| sequence > *last) {
            self.event_bytes = self.event_bytes.saturating_add(line.len());
            self.events.push_back((sequence, line));
        } else if let Err(index) = self
            .events
            .binary_search_by_key(&sequence, |(existing, _)| *existing)
        {
            self.event_bytes = self.event_bytes.saturating_add(line.len());
            self.events.insert(index, (sequence, line));
        } else {
            return;
        }
        while self.events.len() > MAX_REPLAY_EVENTS || self.event_bytes > MAX_REPLAY_BYTES {
            if let Some((evicted_sequence, evicted)) = self.events.pop_front() {
                self.event_bytes = self.event_bytes.saturating_sub(evicted.len());
                let floor = evicted_sequence.saturating_add(1);
                self.replay_floor = Some(
                    self.replay_floor
                        .map_or(floor, |current| current.max(floor)),
                );
            } else {
                break;
            };
        }
    }

    pub(super) fn replay_from<W: Write>(
        &self,
        from_sequence: u64,
        output: &mut W,
    ) -> io::Result<ReplayReport> {
        let first_available = self.events.front().map(|(sequence, _)| *sequence);
        let last_available = self.events.back().map(|(sequence, _)| *sequence);
        let mut gap = self.replay_floor.is_some_and(|floor| from_sequence < floor)
            || from_sequence > self.next_sequence;
        let mut replayed = 0;
        let mut expected = from_sequence;
        for (sequence, line) in self
            .events
            .iter()
            .filter(|(sequence, _)| *sequence >= from_sequence)
        {
            gap |= *sequence != expected;
            expected = sequence.saturating_add(1);
            output.write_all(line.as_bytes())?;
            replayed += 1;
        }
        gap |= expected < self.next_sequence;
        output.flush()?;
        Ok(ReplayReport {
            first_available,
            last_available,
            replayed,
            gap,
        })
    }

    pub(super) fn admit(
        &mut self,
        request_id: Option<&str>,
        fingerprint: &str,
    ) -> Result<RequestIdAdmission, HeadlessError> {
        let Some(request_id) = request_id else {
            return Ok(RequestIdAdmission::New);
        };
        if let Some(record) = self.terminals.get(request_id) {
            return Ok(if record.fingerprint == fingerprint {
                RequestIdAdmission::Replay
            } else {
                RequestIdAdmission::Conflict
            });
        }
        if let Some(existing) = self.unknown.get(request_id) {
            return Ok(if existing == fingerprint {
                RequestIdAdmission::UnknownOutcome
            } else {
                RequestIdAdmission::Conflict
            });
        }
        if let Some(existing) = self.completed.get(request_id) {
            return Ok(if existing == fingerprint {
                RequestIdAdmission::ReplayExpired
            } else {
                RequestIdAdmission::Conflict
            });
        }
        if let Some(existing) = self.in_flight.get(request_id) {
            // A request that is still running has no terminal record to
            // compare against.  Treat every reuse as an in-flight duplicate
            // and keep the original reservation intact; once it completes,
            // the terminal fingerprint enforces payload conflict semantics.
            let _payload_matches = existing == fingerprint;
            return Ok(RequestIdAdmission::InFlightSame);
        }
        // Only unresolved requests bound admission; `completed` is pruned FIFO.
        if self.unknown.len() + self.in_flight.len() >= 16_384 {
            return Ok(RequestIdAdmission::LedgerFull);
        }
        self.persist(ReconnectEntry::Reserved {
            id: request_id.into(),
            fingerprint: fingerprint.into(),
        })?;
        self.in_flight
            .insert(request_id.to_owned(), fingerprint.to_owned());
        Ok(RequestIdAdmission::New)
    }

    pub(super) fn cached_line(&self, request_id: &str) -> Option<&str> {
        self.terminals
            .get(request_id)
            .map(|record| record.line.as_str())
    }

    pub(super) fn release(&mut self, request_id: Option<&str>) -> Result<(), HeadlessError> {
        if let Some(request_id) = request_id {
            self.persist(ReconnectEntry::Released {
                id: request_id.into(),
            })?;
            self.in_flight.remove(request_id);
            self.request_projects.remove(request_id);
        }
        Ok(())
    }

    /// Isolate replay and request-ID state when a host switches to a
    /// different session journal. Sequence numbers remain process-global so
    /// reconnecting clients can still detect that the old prefix is gone.
    /// Every admitted request stays reserved until its terminal response is
    /// cached. A different project can still have queued work when `/new`
    /// commits; dropping its reservation would let a retry overwrite both
    /// the original fingerprint and the project attached to its response.
    pub(super) fn reset_for_session(
        &mut self,
        session: &SessionStore,
        request_id: Option<&str>,
        sequence_floor: u64,
    ) -> Result<(), HeadlessError> {
        if self.journal.as_ref().is_some_and(|journal| {
            fs::canonicalize(session.path()).ok().as_ref() == Some(&journal.session_path)
        }) {
            return Ok(());
        }
        let mut pending: Vec<_> = self.in_flight.iter().collect();
        // Reserve the transition itself first, then use a stable order for
        // the remaining bounded transport ledger.
        pending.sort_by_key(|(id, _)| (Some(id.as_str()) != request_id, id.as_str()));
        let mut next = Self::open_unseeded(session)?;
        for (id, fingerprint) in pending {
            match next.admit(Some(id), fingerprint)? {
                RequestIdAdmission::New => {}
                _ => {
                    return Err(io::Error::other(
                        "session switch request ID conflicts with target journal",
                    )
                    .into());
                }
            }
            if let Some(project) = self.request_projects.get(id) {
                next.request_projects.insert(id.clone(), project.clone());
            }
        }
        while let Some((seq, _)) = next.events.front() {
            if *seq >= sequence_floor {
                break;
            }
            if let Some((_, evicted)) = next.events.pop_front() {
                next.event_bytes = next.event_bytes.saturating_sub(evicted.len());
            }
        }
        next.replay_floor = Some(next.replay_floor.unwrap_or(0).max(sequence_floor));
        next.next_sequence = next.next_sequence.max(sequence_floor);
        next.emission_project = self.emission_project.clone();
        *self = next;
        Ok(())
    }

    pub(super) fn remember_terminal(
        &mut self,
        request_id: String,
        line: String,
    ) -> Result<(), HeadlessError> {
        let fingerprint = self
            .in_flight
            .get(&request_id)
            .cloned()
            .or_else(|| self.completed.get(&request_id).cloned())
            .unwrap_or_default();
        self.persist(ReconnectEntry::Terminal {
            id: request_id.clone(),
            fingerprint,
            line: line.clone(),
        })?;
        self.cache_terminal(request_id, line);
        Ok(())
    }

    pub(super) fn cache_terminal(&mut self, request_id: String, line: String) {
        // A retry of an existing ID replaces its cached line and refreshes
        // its position.  Keeping an explicit FIFO avoids relying on the
        // intentionally unordered `HashMap` iteration order when evicting.
        let fingerprint = self
            .in_flight
            .remove(&request_id)
            .or_else(|| {
                self.terminals
                    .get(&request_id)
                    .map(|record| record.fingerprint.clone())
            })
            .unwrap_or_default();
        if let Some(previous) = self.terminals.remove(&request_id) {
            self.terminal_bytes = self.terminal_bytes.saturating_sub(previous.line.len());
            self.terminal_order.retain(|id| id != &request_id);
        }
        self.terminal_bytes = self.terminal_bytes.saturating_add(line.len());
        if self
            .completed
            .insert(request_id.clone(), fingerprint.clone())
            .is_none()
        {
            self.completed_order.push_back(request_id.clone());
            const MAX_COMPLETED_IDS: usize = 16_384;
            while self.completed_order.len() > MAX_COMPLETED_IDS {
                if let Some(oldest) = self.completed_order.pop_front()
                    && !self.terminals.contains_key(&oldest)
                {
                    self.completed.remove(&oldest);
                }
            }
        }
        self.terminals
            .insert(request_id.clone(), TerminalRecord { fingerprint, line });
        self.terminal_order.push_back(request_id);
        while self.terminal_order.len() > MAX_REPLAY_TERMINALS
            || self.terminal_bytes > MAX_REPLAY_TERMINAL_BYTES
        {
            let Some(evicted) = self.terminal_order.pop_front() else {
                break;
            };
            if let Some(record) = self.terminals.remove(&evicted) {
                self.terminal_bytes = self.terminal_bytes.saturating_sub(record.line.len());
            }
        }
    }
}

/// Hash the normalized wire request, excluding the correlation ID itself.
/// IDs are map keys; payload changes under a reused ID must never be treated
/// as an idempotent retry. Alias spellings are normalized because they have
/// identical dispatch semantics.
pub(super) fn request_fingerprint(request: &StdioRequest) -> Result<String, HeadlessError> {
    let mut normalized = request.clone();
    normalized.id = None;
    if normalized.kind == "slash" {
        normalized.kind = "command".to_owned();
    }
    if normalized.text.is_none() {
        normalized.text = normalized.message.clone();
    }
    normalized.message = None;
    // CRITICAL (`P0-TRAP-05`): Never hash or persist raw host-injected API keys,
    // bearer tokens, secret headers, or proxy credentials into the replay ledger/WAL.
    if let Some(cfg_val) = normalized.config.take() {
        if let Ok(parsed) =
            serde_json::from_value::<crate::core::host_config::HostConfigureRequest>(cfg_val)
        {
            normalized.config = Some(parsed.redacted_summary_value());
        } else {
            normalized.config = Some(json!({ "redacted": true }));
        }
    }
    if is_runtime_intent_request(request) {
        // Runtime intent identity predates the transport WAL and is shared by
        // the two supported wire projections and command/slash aliases.
        normalized.schema_version = crate::protocol::LEGACY_PROTOCOL_VERSION;
    }
    let bytes = serde_json::to_vec(&normalized)?;
    let mut digest = Sha256::new();
    digest.update(b"zenpi-headless-request-v1\0");
    digest.update(bytes);
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn is_runtime_intent_request(request: &StdioRequest) -> bool {
    matches!(request.clone().into_command(), Ok(Command::Slash { input })
        if crate::slash::is_historical_runtime_intent(&input))
}

pub(super) fn replay_terminal_line(line: &str, version: u16) -> Result<String, HeadlessError> {
    let mut response: serde_json::Value = serde_json::from_str(line)?;
    if response["data"]["route"] != "runtime_intent" {
        return Ok(line.to_owned());
    }
    response["schema_version"] = json!(version);
    if response["data"].get("idempotent_replay").is_some() {
        response["data"]["idempotent_replay"] = json!(true);
        response["data"]["created"] = json!(false);
    }
    Ok(serde_json::to_string(&response)? + "\n")
}

#[cfg(test)]
mod replay_session_tests {
    use super::*;

    #[test]
    fn session_reset_preserves_pending_identity_and_durable_terminal_replay() {
        let dir = tempfile::tempdir().unwrap();
        let old =
            SessionStore::open_in_workspace(dir.path().join("old.jsonl"), dir.path()).unwrap();
        let new =
            SessionStore::open_in_workspace(dir.path().join("new.jsonl"), dir.path()).unwrap();
        let project = ProjectContext {
            project_id: "project-a".into(),
            cwd: dir.path().display().to_string(),
            session_id: old.session_id().into(),
        };
        let mut replay = ReplayState::open(&old).unwrap();
        replay.admit(Some("old-completed"), "old-payload").unwrap();
        replay
            .remember_terminal("old-completed".into(), "old terminal\n".into())
            .unwrap();
        replay.admit(Some("queued-a"), "original-payload").unwrap();
        replay
            .request_projects
            .insert("queued-a".into(), project.clone());
        replay.admit(Some("new-b"), "new-payload").unwrap();
        replay.reset_for_session(&new, Some("new-b"), 42).unwrap();
        assert_eq!(
            replay.admit(Some("queued-a"), "changed-payload").unwrap(),
            RequestIdAdmission::InFlightSame
        );
        let response = replay.project_response(
            StdioResponse::success(Some("queued-a".into()), "prompt", None).for_version(2),
        );
        assert_eq!(response.project, Some(project));
        let line = encode_line(&response).unwrap();
        replay
            .remember_terminal("queued-a".into(), line.clone())
            .unwrap();
        replay.close().unwrap();
        let mut restored = ReplayState::open(&new).unwrap();
        assert_eq!(
            restored
                .admit(Some("queued-a"), "original-payload")
                .unwrap(),
            RequestIdAdmission::Replay
        );
        assert_eq!(
            restored.admit(Some("queued-a"), "changed-payload").unwrap(),
            RequestIdAdmission::Conflict
        );
        assert_eq!(restored.cached_line("queued-a"), Some(line.as_str()));
        assert_eq!(
            restored.admit(Some("new-b"), "new-payload").unwrap(),
            RequestIdAdmission::UnknownOutcome
        );
        // Completed IDs from the old session are not imported as pending work.
        assert_eq!(
            restored
                .admit(Some("old-completed"), "fresh-payload")
                .unwrap(),
            RequestIdAdmission::New
        );
    }

    #[test]
    fn session_reset_keeps_unfinished_foreign_request_unknown_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let old = SessionStore::open(dir.path().join("old.jsonl")).unwrap();
        let new = SessionStore::open(dir.path().join("new.jsonl")).unwrap();
        let mut replay = ReplayState::open(&old).unwrap();
        replay.admit(Some("unfinished-a"), "payload-a").unwrap();
        replay.reset_for_session(&new, None, 0).unwrap();
        replay.close().unwrap();
        let mut restored = ReplayState::open(&new).unwrap();
        assert_eq!(
            restored.admit(Some("unfinished-a"), "payload-a").unwrap(),
            RequestIdAdmission::UnknownOutcome
        );
        assert_eq!(
            restored.admit(Some("unfinished-a"), "different").unwrap(),
            RequestIdAdmission::Conflict
        );
    }

    #[test]
    fn conflicting_target_does_not_replace_the_live_source_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let old = SessionStore::open(dir.path().join("old.jsonl")).unwrap();
        let new = SessionStore::open(dir.path().join("new.jsonl")).unwrap();
        let mut target = ReplayState::open(&new).unwrap();
        target.admit(Some("queued-a"), "different").unwrap();
        target.close().unwrap();
        let mut replay = ReplayState::open(&old).unwrap();
        replay.admit(Some("queued-a"), "original").unwrap();
        assert!(replay.reset_for_session(&new, None, 0).is_err());
        assert_eq!(
            replay.in_flight.get("queued-a").map(String::as_str),
            Some("original")
        );
        assert_eq!(
            replay.journal.as_ref().unwrap().session_path,
            fs::canonicalize(old.path()).unwrap()
        );
    }

    #[test]
    fn replay_state_deduplicates_orders_and_detects_tail_and_reset_gaps() {
        let mut state = ReplayState::default();
        state.cache_event(0, "{\"seq\":0}\n".into());
        state.cache_event(2, "{\"seq\":2}\n".into());
        // Duplicate and out-of-order recovery entries keep strict ascending order.
        state.cache_event(2, "{\"seq\":2-dup}\n".into());
        state.cache_event(1, "{\"seq\":1}\n".into());
        state.cache_event(0, "{\"seq\":0-dup}\n".into());
        let mut out = Vec::new();
        let report = state.replay_from(0, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"seq\":0}\n{\"seq\":1}\n{\"seq\":2}\n"
        );
        assert_eq!(report.replayed, 3);
        assert!(!report.gap);
        assert_eq!(report.first_available, Some(0));
        assert_eq!(report.last_available, Some(2));

        // Caught-up cursor has no gap; ahead cursor reports a gap.
        let mut out = Vec::new();
        let caught_up = state.replay_from(3, &mut out).unwrap();
        assert!(out.is_empty());
        assert_eq!(caught_up.replayed, 0);
        assert!(!caught_up.gap);
        let ahead = state.replay_from(4, &mut out).unwrap();
        assert!(ahead.gap);

        // Tail gap (missing sequence 3 before next_sequence 4) is reported.
        let mut tail_gap_state = ReplayState::default();
        tail_gap_state.cache_event(0, "{\"seq\":0}\n".into());
        tail_gap_state.next_sequence = 2;
        let mut out = Vec::new();
        let tail = tail_gap_state.replay_from(0, &mut out).unwrap();
        assert_eq!(tail.replayed, 1);
        assert!(tail.gap);

        // Events below replay_floor are ignored instead of appended out of order.
        state.replay_floor = Some(2);
        state.events.retain(|(seq, _)| *seq >= 2);
        state.cache_event(1, "{\"seq\":1-late}\n".into());
        let mut out = Vec::new();
        let floored = state.replay_from(2, &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "{\"seq\":2}\n");
        assert_eq!(floored.replayed, 1);
        assert!(!floored.gap);
        let mut out = Vec::new();
        let below_floor = state.replay_from(1, &mut out).unwrap();
        assert!(below_floor.gap);

        // Session reset aligns next_sequence with replay_floor and drops stale pre-floor events.
        let dir = tempfile::tempdir().unwrap();
        let old = SessionStore::open(dir.path().join("old.jsonl")).unwrap();
        let new = SessionStore::open(dir.path().join("new.jsonl")).unwrap();
        let mut target = ReplayState::open(&new).unwrap();
        target
            .remember_event(0, "{\"seq\":\"stale-0\"}\n".into())
            .unwrap();
        target.close().unwrap();
        let mut switched = ReplayState::open(&old).unwrap();
        switched.reset_for_session(&new, None, 42).unwrap();
        assert_eq!(switched.next_sequence, 42);
        assert!(switched.events.is_empty());
        let mut out = Vec::new();
        assert!(switched.replay_from(41, &mut out).unwrap().gap);
        assert!(!switched.replay_from(42, &mut out).unwrap().gap);
        assert!(switched.replay_from(43, &mut out).unwrap().gap);
    }
}
