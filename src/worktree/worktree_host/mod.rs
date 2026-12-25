//! Controller-owned lazy worktree lanes; no worker is reconstructed for a receipt query.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use super::{
    worker_progress::WorkerProgress,
    worktree_runner::{WorkerPrompt, WorktreeRunner},
};
use crate::remote::protocol::{Envelope, Message, Operation};
use crate::{
    core::{AgentError, ProcessResult},
    project_workspace::ProjectOwnerPool,
};

mod dispatch;

type Runner = WorktreeRunner<WorkerPrompt, ProcessResult, AgentError>;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct LocalCancelReport {
    pub requested: usize,
    pub deferred: usize,
}

struct Lane {
    runner: Runner,
    progress: WorkerProgress,
    live: Arc<crate::remote::live_text::LivePromptText>,
}

#[derive(Default)]
pub(crate) struct WorktreeHost {
    lanes: BTreeMap<(String, String), Lane>,
}

impl WorktreeHost {
    pub fn is_worker_prompt(request: &Envelope) -> bool {
        matches!(&request.payload, Message::Request { operation: Operation::Prompt, arguments }
            if arguments.get("subtab_id").is_some() || arguments.get("subtab_revision").is_some())
    }

    /// No worker lane needs polling.
    pub fn idle(&self) -> bool {
        self.lanes.is_empty()
    }

    pub fn busy(&self, project: &str) -> bool {
        self.lanes.keys().any(|(id, _)| id == project)
    }

    pub fn poll(&mut self, pool: &mut ProjectOwnerPool) {
        let mut finished = Vec::new();
        for (key, lane) in &mut self.lanes {
            while let Ok(event) = lane.runner.try_next_event() {
                if let crate::runtime::RuntimeEvent::Completed { id, .. }
                | crate::runtime::RuntimeEvent::Rejected { id, .. } = &event
                    && let Some((request, device)) = lane.progress.identity(*id)
                {
                    lane.live.remove(request, device);
                }
                lane.progress.observe(event, false);
            }
            lane.progress.flush(pool);
            if lane.progress.finished() && !lane.runner.quota_change_pending() {
                finished.push(key.clone());
            }
        }
        for key in finished {
            if let Some(lane) = self.lanes.remove(&key) {
                let _ = lane.runner.shutdown_and_join();
            }
            if !self.busy(&key.0) {
                let _ = pool.retire_worker_owners(&key.0);
            }
        }
    }

    pub fn request_shutdown(&self, deadline: Instant) {
        for lane in self.lanes.values() {
            let _ = lane
                .runner
                .try_shutdown_with_grace(deadline.saturating_duration_since(Instant::now()));
        }
    }

    pub fn shutdown(self, pool: &ProjectOwnerPool, deadline: Instant) {
        self.request_shutdown(deadline);
        let mut pending = Vec::new();
        for lane in self.lanes.into_values() {
            let mut progress = lane.progress;
            let _ = lane.runner.shutdown_and_join_with_events(
                deadline.saturating_duration_since(Instant::now()),
                |event| progress.observe(event, true),
            );
            progress.finish_shutdown();
            pending.push(progress);
        }
        let persist_deadline = Instant::now() + Duration::from_millis(250);
        loop {
            for progress in &mut pending {
                progress.flush(pool);
            }
            if pending.iter().all(WorkerProgress::finished) || Instant::now() >= persist_deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod test_helpers;
#[cfg(test)]
mod tests_dispatch;
#[cfg(test)]
mod tests_quota;
#[cfg(test)]
mod tests_status;
