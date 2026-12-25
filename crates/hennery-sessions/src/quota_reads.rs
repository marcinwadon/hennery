//! Reading agents' limits from hosts on demand (plan 2026-12-25): the
//! collector asks a connected host that announced `quota_read` for each
//! agent that is on and installed there, outside any session, and keeps
//! what came back (`Store::record_host_quota`). Asked after a host
//! connects, when the operator opens Usage with data older than they
//! accept, and when they press Refresh; never on a timer.
//!
//! One read at a time per host and agent: a second request for the same
//! pair joins the one in flight. A pair read more recently than
//! `MIN_INTERVAL` (or the caller's `max_age`, when longer) is not read
//! again. A host runs at most `READS_PER_HOST` reads at once; the rest
//! wait their turn. Each read runs in its own task: the one who asked may
//! go (a closed page, a locked phone) and the answer is still kept. A
//! failed or empty answer changes nothing in the store; an account that
//! answers with no limits keeps the limits it last reported, from a host
//! or a session, and the read counts as `empty`.
//! After a host connects, a pair tried within `ON_CONNECT_MAX_AGE`, with
//! whatever outcome, is not tried again (the collector remembers its
//! attempts while it runs); Refresh tries a failed pair again at once.
//! A host of 0.19.0 or earlier announces no `quota_read`: it is sent no
//! frame and its sessions' reports stand as before.

use crate::AppState;
use crate::hub::RequestError;
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use hennery_proto::frames::{Capability, CollectorFrame, HostFrame};
use hennery_proto::usage::{QuotaRead, QuotaReadOutcome};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::Semaphore;

/// A pair is not read again this soon after its last reading, whoever
/// asks (decision 5).
pub const MIN_INTERVAL: Duration = Duration::from_secs(30);
/// How long the collector waits for a host's answer: longer than the
/// host's own bound (`hennery_host::quota_read::READ_BOUND`, 40 s), so
/// the host's verdict arrives first.
pub const READ_TIMEOUT: Duration = Duration::from_secs(45);
/// After a host connects, only pairs without a reading, or an attempt,
/// this recent are read (decision 5).
pub const ON_CONNECT_MAX_AGE: Duration = Duration::from_secs(5 * 60);
/// Reads in flight on one host at once; the rest queue.
pub const READS_PER_HOST: usize = 2;

type Pair = (String, String);
type Pending = Shared<BoxFuture<'static, QuotaRead>>;

/// The reads in flight and the per-host bound. One per collector
/// (`AppState::quota_reads`).
pub struct QuotaReads {
    min_interval: Duration,
    timeout: Duration,
    inflight: Arc<Mutex<BTreeMap<Pair, Pending>>>,
    slots: Arc<Mutex<BTreeMap<String, Arc<Semaphore>>>>,
    /// When each pair was last tried, whatever came of it.
    attempts: Arc<Mutex<BTreeMap<Pair, Instant>>>,
    /// The connection each host was last read for on connect.
    connections: Mutex<BTreeMap<String, u64>>,
}

impl Default for QuotaReads {
    fn default() -> Self {
        Self::new(MIN_INTERVAL, READ_TIMEOUT)
    }
}

impl QuotaReads {
    pub fn new(min_interval: Duration, timeout: Duration) -> Self {
        Self {
            min_interval,
            timeout,
            inflight: Arc::default(),
            slots: Arc::default(),
            attempts: Arc::default(),
            connections: Mutex::default(),
        }
    }

    /// Read every agent of every connected host that can be read, or of
    /// `only`, except pairs with a reading younger than `max_age` (or
    /// `MIN_INTERVAL`, when longer). The outcome of each pair, read or
    /// not, in no particular order.
    pub async fn refresh(&self, state: &AppState, max_age: Option<Duration>, only: Option<&str>) -> Vec<QuotaRead> {
        self.refresh_skipping(state, max_age, only, None).await
    }

    /// `refresh`, leaving out pairs tried within `skip_tried_within`
    /// whatever the outcome; those get no entry in the answer.
    async fn refresh_skipping(
        &self,
        state: &AppState,
        max_age: Option<Duration>,
        only: Option<&str>,
        skip_tried_within: Option<Duration>,
    ) -> Vec<QuotaRead> {
        let hosts: Vec<String> = match only {
            Some(host) => vec![host.to_string()],
            None => state.hub.connected_hosts(),
        };
        let floor = max_age.unwrap_or(Duration::ZERO).max(self.min_interval);
        let newest = newest_readings(state);
        let now = OffsetDateTime::now_utc();
        let tried: BTreeMap<Pair, Instant> = match skip_tried_within {
            Some(_) => self
                .attempts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            None => BTreeMap::new(),
        };
        let mut fresh = Vec::new();
        let mut reads = Vec::new();
        for host in hosts {
            if !state.hub.has_capability(&host, Capability::QuotaRead) {
                continue;
            }
            let agents = match state.store.host_agents(&host) {
                Ok(Some(report)) => report.agents,
                Ok(None) => continue,
                Err(err) => {
                    tracing::warn!(%host, error = %err, "reading the host's agents failed");
                    continue;
                }
            };
            for agent in agents.into_iter().filter(|a| a.enabled && a.launchable) {
                let pair = (host.clone(), agent.agent.clone());
                if let Some(within) = skip_tried_within
                    && tried.get(&pair).is_some_and(|at| at.elapsed() < within)
                {
                    continue;
                }
                let age = newest.get(&pair).map(|at| (now - *at).unsigned_abs());
                if age.is_some_and(|age| age < floor) {
                    fresh.push(QuotaRead {
                        host_id: host.clone(),
                        agent: agent.agent,
                        outcome: QuotaReadOutcome::Fresh,
                        code: None,
                    });
                    continue;
                }
                reads.push(self.read(state, &host, &agent.agent));
            }
        }
        let mut out = futures::future::join_all(reads).await;
        out.extend(fresh);
        out
    }

    /// The read of `agent` on `host` in flight, or a new one. The read
    /// itself runs in its own task, whoever waits for it: its answer is
    /// kept and its entry and slot freed when it ends, however it ends.
    pub fn read(&self, state: &AppState, host: &str, agent: &str) -> Pending {
        let key = (host.to_string(), agent.to_string());
        let mut inflight = self.inflight.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pending) = inflight.get(&key) {
            return pending.clone();
        }
        let slots = self.slots.clone();
        let state = state.clone();
        let timeout = self.timeout;
        let host = host.to_string();
        let agent = agent.to_string();
        let over = Over {
            inflight: self.inflight.clone(),
            attempts: self.attempts.clone(),
            key: key.clone(),
        };
        let task = tokio::spawn({
            let (host, agent) = (host.clone(), agent.clone());
            async move {
                let _over = over;
                perform(&state, &host, &agent, slots, timeout).await
            }
        });
        let pending: Pending = async move {
            task.await.unwrap_or_else(|_| QuotaRead {
                host_id: host,
                agent,
                outcome: QuotaReadOutcome::Failed,
                code: Some("collector".to_string()),
            })
        }
        .boxed()
        .shared();
        inflight.insert(key, pending.clone());
        pending
    }

    /// `host`'s connection `conn_id` reported its agents: read what is
    /// stale there and was not tried lately, once per connection, off
    /// this task.
    pub fn on_agents(&self, state: &AppState, host: &str, conn_id: u64) {
        {
            let mut connections = self
                .connections
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if connections.get(host) == Some(&conn_id) {
                return;
            }
            connections.insert(host.to_string(), conn_id);
        }
        if !state.hub.has_capability(host, Capability::QuotaRead) {
            return;
        }
        let state = state.clone();
        let host = host.to_string();
        tokio::spawn(async move {
            let reads = state
                .quota_reads
                .refresh_skipping(&state, Some(ON_CONNECT_MAX_AGE), Some(&host), Some(ON_CONNECT_MAX_AGE))
                .await;
            for read in reads.iter().filter(|r| r.outcome == QuotaReadOutcome::Failed) {
                tracing::info!(%host, agent = %read.agent, code = ?read.code, "limits not read after connect");
            }
        });
    }

    /// A read of `agent` on `host` is in flight.
    pub fn is_reading(&self, host: &str, agent: &str) -> bool {
        self.inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&(host.to_string(), agent.to_string()))
    }
}

/// A read's end, on its task: the attempt noted and the pair free again,
/// whether the read answered or panicked.
struct Over {
    inflight: Arc<Mutex<BTreeMap<Pair, Pending>>>,
    attempts: Arc<Mutex<BTreeMap<Pair, Instant>>>,
    key: Pair,
}

impl Drop for Over {
    fn drop(&mut self) {
        self.attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(self.key.clone(), Instant::now());
        self.inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

/// The account has limits on record, from a host or a session: an answer
/// without any must not take their place.
fn has_limits_on_record(state: &AppState, key: &str) -> bool {
    let with_meters = |pools: &[hennery_proto::usage::QuotaPool]| pools.iter().any(|p| !p.meters.is_empty());
    let hosts = state.store.host_quota_rows().unwrap_or_else(|err| {
        tracing::warn!(error = %err, "reading the hosts' limits failed");
        Vec::new()
    });
    if hosts
        .iter()
        .any(|row| row.account_key.as_deref() == Some(key) && with_meters(&row.report.pools))
    {
        return true;
    }
    let sessions = state.store.quota_rows().unwrap_or_else(|err| {
        tracing::warn!(error = %err, "reading the sessions' limits failed");
        Vec::new()
    });
    sessions
        .iter()
        .any(|row| row.account_key.as_deref() == Some(key) && with_meters(&row.report.pools))
}

/// When each host and agent was last read, from either source.
fn newest_readings(state: &AppState) -> BTreeMap<Pair, OffsetDateTime> {
    let mut newest: BTreeMap<Pair, OffsetDateTime> = BTreeMap::new();
    let mut note = |host: &str, agent: &str, at: &str| {
        let Ok(at) = OffsetDateTime::parse(at, &Rfc3339) else {
            return;
        };
        let entry = newest.entry((host.to_string(), agent.to_string())).or_insert(at);
        if at > *entry {
            *entry = at;
        }
    };
    match state.store.quota_rows() {
        Ok(rows) => rows
            .iter()
            .for_each(|row| note(&row.host_id, &row.agent, &row.reported_at)),
        Err(err) => tracing::warn!(error = %err, "reading the sessions' limits failed"),
    }
    match state.store.host_quota_rows() {
        Ok(rows) => rows
            .iter()
            .for_each(|row| note(&row.host_id, &row.agent, &row.reported_at)),
        Err(err) => tracing::warn!(error = %err, "reading the hosts' limits failed"),
    }
    newest
}

/// One read: wait for a slot on the host, ask, keep a valid answer.
async fn perform(
    state: &AppState,
    host: &str,
    agent: &str,
    slots: Arc<Mutex<BTreeMap<String, Arc<Semaphore>>>>,
    timeout: Duration,
) -> QuotaRead {
    let semaphore = slots
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(host.to_string())
        .or_insert_with(|| Arc::new(Semaphore::new(READS_PER_HOST)))
        .clone();
    let _slot = semaphore.acquire().await;
    let request_id = format!("quota-{}", uuid::Uuid::now_v7());
    let frame = CollectorFrame::ReadQuota {
        request_id: request_id.clone(),
        agent: agent.to_string(),
    };
    let read = |outcome, code: Option<&str>| QuotaRead {
        host_id: host.to_string(),
        agent: agent.to_string(),
        outcome,
        code: code.map(str::to_string),
    };
    match state.hub.probe(host, &request_id, frame, timeout).await {
        Ok(HostFrame::QuotaRead { report, .. }) => {
            if !report.valid() {
                return read(QuotaReadOutcome::Failed, Some("empty"));
            }
            // An account with no limits this time: what it last reported
            // stays, with its own time. An account that never had any (an
            // API key, say) is kept as it is, and that is no failure.
            let no_limits = report.pools.iter().all(|p| p.meters.is_empty());
            if no_limits
                && let Some(key) = crate::account_usage::account_key(agent, report.account.as_ref())
                && has_limits_on_record(state, &key)
            {
                return read(QuotaReadOutcome::Failed, Some("empty"));
            }
            match state
                .store
                .record_host_quota(host, agent, &report, &crate::store::now())
            {
                Ok(()) => read(QuotaReadOutcome::Read, None),
                Err(err) => {
                    tracing::warn!(%host, %agent, error = %err, "keeping the limit reading failed");
                    read(QuotaReadOutcome::Failed, Some("store"))
                }
            }
        }
        Ok(other) => {
            tracing::warn!(%host, %agent, frame = ?other.probe_request_id(), "an unexpected answer to a limit read");
            read(QuotaReadOutcome::Failed, Some("adapter_failed"))
        }
        Err(RequestError::Rejected { code, .. }) if code == "quota_unsupported" => {
            read(QuotaReadOutcome::Unsupported, None)
        }
        Err(RequestError::Rejected { code, .. }) => read(QuotaReadOutcome::Failed, Some(&code)),
        Err(RequestError::Unsupported) => read(QuotaReadOutcome::Unsupported, None),
        Err(RequestError::NotConnected) => read(QuotaReadOutcome::Failed, Some("host_offline")),
        Err(RequestError::DeliveryUnknown) if !state.hub.is_ready(host) => {
            read(QuotaReadOutcome::Failed, Some("host_offline"))
        }
        Err(RequestError::DeliveryUnknown) => read(QuotaReadOutcome::Failed, Some("timeout")),
        Err(RequestError::Busy) => read(QuotaReadOutcome::Failed, Some("busy")),
        Err(_) => read(QuotaReadOutcome::Failed, Some("adapter_failed")),
    }
}
