//! Single-process multi-session router with pinned-active LRU eviction inside
//! `--mode headless` (`ZPP-031`, Issue `#29` P2-11).
//!
//! Keeps the 3-mode public boundary (`tui` / `solo` / `headless`) intact while
//! allowing a desktop host like Zenwork to multiplex multiple `session_id`s over
//! one long-lived headless process. Active sessions (running turns, pending
//! approvals, or delegated tools) are pinned and NEVER evicted; evicting idle
//! sessions calls `crate::slab::trim_allocator_heaps()` to keep RSS bounded.
#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::core::Agent;
use crate::slab::trim_allocator_heaps;

pub const DEFAULT_MAX_RESIDENT_SESSIONS: usize = 8;
pub const MAX_RESIDENT_SESSIONS_CEILING: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRouterConfig {
    pub max_resident_sessions: usize,
}

impl Default for SessionRouterConfig {
    fn default() -> Self {
        Self {
            max_resident_sessions: DEFAULT_MAX_RESIDENT_SESSIONS,
        }
    }
}

impl SessionRouterConfig {
    pub fn clamped(max_resident_sessions: usize) -> Self {
        Self {
            max_resident_sessions: max_resident_sessions.clamp(1, MAX_RESIDENT_SESSIONS_CEILING),
        }
    }
}

struct ResidentSession {
    session_id: String,
    session_path: PathBuf,
    agent: Arc<Mutex<Agent>>,
    pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterSessionSummary {
    pub session_id: String,
    pub session_path: String,
    pub pinned: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvictionReceipt {
    pub evicted_session_ids: Vec<String>,
    pub resident_count: usize,
}

/// Pinned-active LRU cache of resident headless sessions keyed by `session_id`.
pub struct SessionRouter {
    config: SessionRouterConfig,
    active_session_id: Option<String>,
    sessions: HashMap<String, ResidentSession>,
    lru_order: VecDeque<String>,
}

impl SessionRouter {
    pub fn new(config: SessionRouterConfig) -> Self {
        Self {
            config: SessionRouterConfig::clamped(config.max_resident_sessions),
            active_session_id: None,
            sessions: HashMap::new(),
            lru_order: VecDeque::new(),
        }
    }

    pub const fn max_resident_sessions(&self) -> usize {
        self.config.max_resident_sessions
    }

    pub fn resident_count(&self) -> usize {
        self.sessions.len()
    }

    pub fn active_session_id(&self) -> Option<&str> {
        self.active_session_id.as_deref()
    }

    /// Register or refresh a resident session and evict oldest unpinned entries
    /// above `max_resident_sessions`.
    pub fn register(
        &mut self,
        session_id: impl Into<String>,
        session_path: PathBuf,
        agent: Arc<Mutex<Agent>>,
    ) -> EvictionReceipt {
        let sid = session_id.into();
        self.touch_lru(&sid);
        self.sessions.insert(
            sid.clone(),
            ResidentSession {
                session_id: sid.clone(),
                session_path,
                agent,
                pinned: false,
            },
        );
        self.active_session_id = Some(sid);
        self.evict_idle_over_budget()
    }

    /// Resolve a session by optional `session_id` (falling back to the active session).
    pub fn resolve(&mut self, session_id: Option<&str>) -> Option<Arc<Mutex<Agent>>> {
        let target = match session_id {
            Some(id) => id.to_owned(),
            None => self.active_session_id.clone()?,
        };
        if let Some(entry) = self.sessions.get(&target) {
            let agent = Arc::clone(&entry.agent);
            self.active_session_id = Some(target.clone());
            self.touch_lru(&target);
            Some(agent)
        } else {
            None
        }
    }

    /// Pin or unpin a session (active turns, pending approvals, or delegated
    /// host tools MUST pin their session so LRU eviction never drops it).
    pub fn set_pinned(&mut self, session_id: &str, pinned: bool) -> bool {
        if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.pinned = pinned;
            true
        } else {
            false
        }
    }

    pub fn is_pinned(&self, session_id: &str) -> bool {
        self.sessions
            .get(session_id)
            .is_some_and(|entry| entry.pinned)
    }

    /// Explicitly evict an idle (unpinned) session by ID.
    pub fn evict_session(&mut self, session_id: &str) -> Result<bool, String> {
        if let Some(entry) = self.sessions.get(session_id)
            && entry.pinned
        {
            return Err(format!("cannot evict pinned active session `{session_id}`"));
        }
        let removed = self.sessions.remove(session_id).is_some();
        if removed {
            self.lru_order.retain(|id| id != session_id);
            if self.active_session_id.as_deref() == Some(session_id) {
                self.active_session_id = self.lru_order.back().cloned();
            }
            trim_allocator_heaps();
        }
        Ok(removed)
    }

    /// Evict oldest unpinned sessions until `resident_count <= max_resident_sessions`
    /// (or only pinned sessions remain).
    pub fn evict_idle_over_budget(&mut self) -> EvictionReceipt {
        let mut evicted = Vec::new();
        while self.sessions.len() > self.config.max_resident_sessions {
            let candidate = self
                .lru_order
                .iter()
                .find(|id| self.sessions.get(*id).is_some_and(|entry| !entry.pinned))
                .cloned();
            let Some(victim_id) = candidate else {
                break;
            };
            self.sessions.remove(&victim_id);
            self.lru_order.retain(|id| id != &victim_id);
            if self.active_session_id.as_deref() == Some(victim_id.as_str()) {
                self.active_session_id = self.lru_order.back().cloned();
            }
            evicted.push(victim_id);
        }
        if !evicted.is_empty() {
            trim_allocator_heaps();
        }
        EvictionReceipt {
            evicted_session_ids: evicted,
            resident_count: self.sessions.len(),
        }
    }

    pub fn summaries(&self) -> Vec<RouterSessionSummary> {
        self.lru_order
            .iter()
            .filter_map(|id| self.sessions.get(id))
            .map(|entry| RouterSessionSummary {
                session_id: entry.session_id.clone(),
                session_path: entry.session_path.display().to_string(),
                pinned: entry.pinned,
            })
            .collect()
    }

    fn touch_lru(&mut self, session_id: &str) {
        self.lru_order.retain(|id| id != session_id);
        self.lru_order.push_back(session_id.to_owned());
    }
}
