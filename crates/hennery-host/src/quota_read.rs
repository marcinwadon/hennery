//! Reading an agent's account and limits on demand (usage on demand,
//! 2026-12-25): the collector's `read_quota`, answered with a disposable
//! adapter as the catalog probe is, two at a time on a host and one per
//! agent at a time. Nothing of it is a session: no outbox, no registry
//! entry, no history.

use crate::adapter::AgentCommand;
use crate::profile::Profile;
use hennery_proto::usage::QuotaReport;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;

/// How long one read may take, the adapter's start and `session/new`
/// included (Claude's adapter opens a session for its usage).
pub const READ_BOUND: Duration = Duration::from_secs(40);

/// The reads a host runs at once.
pub const READS_AT_ONCE: usize = 2;

#[derive(Clone)]
pub struct QuotaReads {
    slots: Arc<Semaphore>,
    active: Arc<Mutex<BTreeSet<String>>>,
    bound: Duration,
}

impl Default for QuotaReads {
    fn default() -> Self {
        Self::new(READS_AT_ONCE, READ_BOUND)
    }
}

impl QuotaReads {
    pub fn new(at_once: usize, bound: Duration) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(at_once)),
            active: Arc::default(),
            bound,
        }
    }

    /// Read `agent`'s account and limits with `command` in `cwd`. The
    /// error is one of a few words, for the collector: `busy` (this agent
    /// is being read, or the host runs its two reads already), `timeout`,
    /// `quota_unsupported`, `empty`, `no_account`, `adapter_failed`; the
    /// cause stays in this host's log.
    pub async fn read(
        &self,
        agent: &str,
        command: AgentCommand,
        profile: Profile,
        cwd: PathBuf,
    ) -> Result<QuotaReport, &'static str> {
        let _permit = self.slots.clone().try_acquire_owned().map_err(|_| "busy")?;
        let _lease = Lease::take(self, agent).ok_or("busy")?;
        crate::session::probe_quota_read(&command, cwd, profile, self.bound)
            .await
            .map_err(|error| {
                tracing::debug!(%agent, error = %format!("{error:#}"), "quota read failed");
                match error.to_string().as_str() {
                    "quota_unsupported" => "quota_unsupported",
                    "empty" => "empty",
                    "no_account" => "no_account",
                    "quota read timed out" => "timeout",
                    _ => "adapter_failed",
                }
            })
    }

    /// Whether `agent` is being read now.
    pub fn is_reading(&self, agent: &str) -> bool {
        self.active.lock().expect("quota reads").contains(agent)
    }
}

/// One agent's read in progress; dropping it frees the agent.
struct Lease {
    active: Arc<Mutex<BTreeSet<String>>>,
    agent: String,
}

impl Lease {
    fn take(reads: &QuotaReads, agent: &str) -> Option<Self> {
        let mut active = reads.active.lock().expect("quota reads");
        if !active.insert(agent.to_string()) {
            return None;
        }
        Some(Self {
            active: reads.active.clone(),
            agent: agent.to_string(),
        })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.active.lock().expect("quota reads").remove(&self.agent);
    }
}
