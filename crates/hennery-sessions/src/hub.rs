//! Connected hosts and in-flight collector→host requests.

use hennery_proto::frames::{AgentIsolation, Capabilities, Capability, CollectorFrame, HostFrame, SessionBody};
use hennery_proto::rest::EventDto;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Why a request produced no fact.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestError {
    /// The host is not connected, or is connected but not yet reconciled.
    NotConnected,
    /// The host rejected the request; nothing happened.
    Rejected {
        code: String,
        message: String,
    },
    /// The connection dropped or the timeout passed: the request may or may
    /// not have been delivered. Reconciled after the host's next handshake.
    DeliveryUnknown,
    /// The host's connection lacks the capability the probe needs (ACP core
    /// §3.3); nothing was sent.
    Unsupported,
    /// The host's connection cannot take the MCP servers a start or resume
    /// carries (`HostConn::takes`, plan 8c): it did not announce
    /// `mcp_servers`, or does not isolate the agent and isolation was not
    /// waived. Nothing was sent.
    McpUndeliverable,
    McpSourceUnsupported,
    /// The host's connection did not announce `hook_sets`, and the start,
    /// resume or attach carries hook sets (skills spec §8). Nothing was
    /// sent.
    HookSetsUnsupported,
    /// The connection has `MAX_PROBES` probes in flight already; nothing
    /// was sent.
    Busy,
}

/// The most probes one host connection has in flight (decision 1): a probe
/// that times out keeps its connection, so its host may still be working
/// on it.
pub const MAX_PROBES: usize = 8;

/// The fact that completes a request, besides a rejection of its
/// `request_id` (ACP core §3.2, §3.3).
enum CompletedBy {
    /// A fact that carries the `request_id` (`resolve`).
    Request,
    /// A fact that names only the session: `session_parked`,
    /// `session_closed` (`resolve_session`).
    Session(String),
    /// The turn's `turn_ended` (`resolve_turn`): `cancel_turn`. Scoped to
    /// its session too, so a host cannot complete another session's waiter
    /// merely by naming that turn_id under a session it owns (final review
    /// M1).
    Turn { session_id: String, turn_id: String },
}

/// The outbound command defines which session fact may answer its waiter.
/// Correlation IDs alone do not authorize a host or a different command's fact.
struct ExpectedReply {
    session_id: String,
    kind: ReplyKind,
}

enum ReplyKind {
    Start,
    Prompt(String),
    Config,
    Park,
    Close,
    Cancel(String),
}

impl ExpectedReply {
    fn from_frame(frame: &CollectorFrame) -> Option<Self> {
        let (session_id, kind) = match frame {
            CollectorFrame::StartSession { session_id, .. } | CollectorFrame::ResumeSession { session_id, .. } => {
                (session_id, ReplyKind::Start)
            }
            CollectorFrame::Prompt {
                session_id, turn_id, ..
            } => (session_id, ReplyKind::Prompt(turn_id.clone())),
            CollectorFrame::SetConfig { session_id, .. } => (session_id, ReplyKind::Config),
            CollectorFrame::ParkSession { session_id, .. } => (session_id, ReplyKind::Park),
            CollectorFrame::CloseSession { session_id, .. } => (session_id, ReplyKind::Close),
            CollectorFrame::CancelTurn {
                session_id, turn_id, ..
            } => (session_id, ReplyKind::Cancel(turn_id.clone())),
            _ => return None,
        };
        Some(Self {
            session_id: session_id.clone(),
            kind,
        })
    }

    fn matches(&self, session_id: &str, fact: &SessionBody) -> bool {
        self.session_id == session_id
            && match (&self.kind, fact) {
                (ReplyKind::Start, SessionBody::SessionStarted { .. })
                | (ReplyKind::Config, SessionBody::ConfigApplied { .. })
                | (ReplyKind::Park, SessionBody::SessionParked { .. })
                | (ReplyKind::Close, SessionBody::SessionClosed) => true,
                (ReplyKind::Prompt(expected), SessionBody::TurnStarted { turn_id, .. })
                | (ReplyKind::Cancel(expected), SessionBody::TurnEnded { turn_id, .. }) => expected == turn_id,
                _ => false,
            }
    }
}

/// What a request changed in the store before it was sent. A rejection
/// means nothing happened on the host, so the socket task undoes it when
/// the rejection arrives: it sees every rejection, even when the HTTP
/// handler that sent the request is gone (its client disconnected).
#[derive(Debug, Clone, PartialEq)]
pub enum Undo {
    /// A start or resume left the session `starting`: it becomes `failed`
    /// with the rejection's code.
    Start { session_id: String },
    /// A prompt holds the session's turn slot as `sent`: the turn is
    /// removed.
    Prompt { session_id: String, turn_id: String },
}

struct Waiter {
    /// The connection the request went out on: only its loss or its
    /// timeout concerns this waiter, and only its replies may complete it.
    conn_id: u64,
    completed_by: CompletedBy,
    expected: ExpectedReply,
    undo: Option<Undo>,
    tx: oneshot::Sender<Result<SessionBody, RequestError>>,
}

/// A probe in flight (ACP core §3.3): a request answered by a reply frame
/// that is not outboxed and changes no state (`list_projects`,
/// `browse_directory`). Kept apart from the session waiters, and scoped to
/// the connection it went out on: only that connection's reply answers it.
struct Probe {
    conn_id: u64,
    tx: oneshot::Sender<Result<HostFrame, RequestError>>,
}

struct HostConn {
    conn_id: u64,
    tx: mpsc::UnboundedSender<CollectorFrame>,
    /// Requests are sent only after the post-`resend_complete`
    /// reconciliation, so nothing sent on this connection is mistaken for
    /// something lost on the previous one (ACP core §5.1).
    ready: bool,
    kicked: CancellationToken,
    /// Cancelled once this connection is unregistered (or replaced).
    ended: CancellationToken,
    /// From this connection's `hello` (ACP core §3.3).
    capabilities: Capabilities,
    /// From the same `hello`: per agent, how it isolates MCP servers.
    mcp_isolation: AgentIsolation,
    runtime_profiles: std::collections::BTreeMap<String, hennery_proto::delegation_host::RuntimeProfile>,
}

pub(super) fn supports_steering_content(capabilities: &Capabilities, content: &[serde_json::Value]) -> bool {
    content.iter().all(|block| match block["type"].as_str() {
        Some("image") => capabilities.has(Capability::Images),
        Some("file") => capabilities.has(Capability::Files),
        _ => true,
    })
}

impl HostConn {
    /// The frame carries hook sets this connection cannot apply.
    fn refuses_hooks(&self, frame: &CollectorFrame) -> bool {
        frame.hooks_delivery().is_some() && !self.capabilities.has(Capability::HookSets)
    }
    fn adapt_context(&self, frame: &mut CollectorFrame) {
        if !self.capabilities.has(Capability::PluginContext)
            && let CollectorFrame::Prompt { plugin_context, .. } = frame
        {
            *plugin_context = None;
        }
    }
    /// Whether `frame` may go out on this connection (plan 8c, the lane's
    /// L3): MCP servers only to a host that announced `mcp_servers`, which
    /// would otherwise ignore them unseen, and only for an agent it
    /// isolates, unless the collector waived that. Checked under the hosts
    /// lock, against the very connection the frame goes out on, so a host
    /// that reconnects on an older build cannot slip in between.
    fn takes(&self, frame: &CollectorFrame) -> bool {
        if let CollectorFrame::Steer { content, .. } = frame
            && !(self.capabilities.has(Capability::Steering) && supports_steering_content(&self.capabilities, content))
        {
            return false;
        }
        if matches!(frame, CollectorFrame::SetIdleTimeout { .. }) && !self.capabilities.has(Capability::IdleTimeout) {
            return false;
        }
        if matches!(frame, CollectorFrame::SetIdleHold { .. }) && !self.capabilities.has(Capability::IdleHold) {
            return false;
        }
        if matches!(
            frame,
            CollectorFrame::SkillSync { .. } | CollectorFrame::SkillArchive { .. }
        ) && !self.capabilities.has(Capability::Skills)
        {
            return false;
        }
        if matches!(
            frame,
            CollectorFrame::DelegatedAttach { .. } | CollectorFrame::DelegatedPrompt { .. }
        ) && !self.capabilities.has(Capability::DelegationConfig)
        {
            return false;
        }
        if matches!(
            frame,
            CollectorFrame::Prompt {
                plugin_context: Some(_),
                ..
            } | CollectorFrame::DelegatedPrompt {
                plugin_context: Some(_),
                ..
            }
        ) && !self.capabilities.has(Capability::PluginContext)
        {
            return false;
        }
        self.takes_mcp(frame) && !self.refuses_hooks(frame)
    }

    /// The MCP part of `takes`: whether the servers (or the source policy)
    /// the frame carries may go out on this connection.
    fn takes_mcp(&self, frame: &CollectorFrame) -> bool {
        let Some(mcp) = frame.mcp_delivery() else {
            return true;
        };
        if let Some(source) = &mcp.source_policy {
            return !mcp.isolation_waived
                && source.policy != hennery_proto::mcp_source::McpSourcePolicy::Legacy
                && frame.agent().is_some_and(|agent| {
                    source
                        .policy
                        .supported(&self.capabilities, self.mcp_isolation.get(agent))
                });
        }
        mcp.mcp_servers.is_empty()
            || (self.capabilities.has(Capability::McpServers)
                && (mcp.isolation_waived || frame.agent().is_some_and(|agent| self.mcp_isolation.isolates(agent))))
    }
}

impl HostConn {
    /// Reconciled and not kicked. A kicked connection may linger until its
    /// socket task notices (a stuck socket, a revoke whose wait timed out),
    /// but nothing is routed to it any more, and it is not listed as
    /// connected (final review M1). Read from the token, not cleared in
    /// `ready`, so every kick counts, the watchdog's included (`expire`
    /// holds no hosts lock), and a `mark_ready` landing after it too.
    fn routable(&self) -> bool {
        self.ready && !self.kicked.is_cancelled()
    }
}

/// A registered host connection.
pub struct Registration {
    pub conn_id: u64,
    /// Cancelled when the hub drops this connection (a request timed out on
    /// it); the socket task must then close the socket.
    pub kicked: CancellationToken,
}

pub struct Hub {
    next_conn: AtomicU64,
    // Lock order: last_conn -> Store owner gate/connection -> hosts ->
    // waiters or probes. Registration skips Store; no hosts holder calls
    // into Store or acquires last_conn. Offline callbacks may write Store,
    // whose committed idle-hold publication takes hosts before returning.
    hosts: Mutex<HashMap<String, HostConn>>,
    /// The latest connection each host registered (kept after it ends), so
    /// an offline timer can tell whether the host came back since.
    last_conn: Mutex<HashMap<String, u64>>,
    /// Shared with each waiter's watchdog (`expire`).
    waiters: Arc<Mutex<HashMap<String, Waiter>>>,
    /// Probes in flight, by request id.
    probes: Mutex<HashMap<String, Probe>>,
    events: broadcast::Sender<EventDto>,
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Hub {
    pub fn new() -> Self {
        Self {
            next_conn: AtomicU64::new(1),
            hosts: Mutex::new(HashMap::new()),
            last_conn: Mutex::new(HashMap::new()),
            waiters: Arc::new(Mutex::new(HashMap::new())),
            probes: Mutex::new(HashMap::new()),
            events: broadcast::channel(1024).0,
        }
    }

    /// Register a host connection (not yet ready) with the capabilities and
    /// the MCP isolation its `hello` announced. A second live connection for
    /// the same host id is refused, never allowed to supersede the first
    /// silently.
    pub fn register(
        &self,
        host_id: &str,
        tx: mpsc::UnboundedSender<CollectorFrame>,
        capabilities: Capabilities,
        mcp_isolation: AgentIsolation,
    ) -> Option<Registration> {
        self.register_with_profiles(host_id, tx, capabilities, mcp_isolation, Default::default())
    }

    /// Installed profile identity belongs to one authenticated connection.
    pub fn register_with_profiles(
        &self,
        host_id: &str,
        tx: mpsc::UnboundedSender<CollectorFrame>,
        capabilities: Capabilities,
        mcp_isolation: AgentIsolation,
        runtime_profiles: std::collections::BTreeMap<String, hennery_proto::delegation_host::RuntimeProfile>,
    ) -> Option<Registration> {
        let mut last = self.last_conn.lock().expect("last_conn lock");
        let mut hosts = self.hosts.lock().expect("hosts lock");
        if hosts.get(host_id).is_some_and(|h| !h.tx.is_closed()) {
            return None;
        }
        let conn_id = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let kicked = CancellationToken::new();
        let replaced = hosts.insert(
            host_id.to_string(),
            HostConn {
                conn_id,
                tx,
                ready: false,
                kicked: kicked.clone(),
                ended: CancellationToken::new(),
                capabilities,
                mcp_isolation,
                runtime_profiles,
            },
        );
        if let Some(old) = replaced {
            old.ended.cancel();
        }
        last.insert(host_id.to_string(), conn_id);
        Some(Registration { conn_id, kicked })
    }

    /// Run `f` only if `host_id` has registered no connection since `since`
    /// (`None`: none since this collector started). The lock is held while
    /// `f` runs, so a reconnect waits for it and its reconciliation sees
    /// whatever `f` wrote (ACP core §5.3).
    pub fn if_offline_since<R>(&self, host_id: &str, since: Option<u64>, f: impl FnOnce() -> R) -> Option<R> {
        let last = self.last_conn.lock().expect("last_conn lock");
        (last.get(host_id).copied() == since).then(f)
    }

    /// Reconciliation for this connection is done: requests may flow.
    pub fn mark_ready(&self, host_id: &str, conn_id: u64) {
        if let Some(h) = self.hosts.lock().expect("hosts lock").get_mut(host_id)
            && h.conn_id == conn_id
        {
            h.ready = true;
        }
    }

    /// Drop a connection and fail its in-flight requests as delivery-unknown.
    /// Requests a newer connection of the same host carries are untouched.
    pub fn unregister(&self, host_id: &str, conn_id: u64) {
        let mut hosts = self.hosts.lock().expect("hosts lock");
        if hosts.get(host_id).is_some_and(|h| h.conn_id == conn_id)
            && let Some(gone) = hosts.remove(host_id)
        {
            gone.ended.cancel();
        }
        drop(hosts);
        let mut waiters = self.waiters.lock().expect("waiters lock");
        let ids: Vec<String> = waiters
            .iter()
            .filter(|(_, w)| w.conn_id == conn_id)
            .map(|(k, _)| k.clone())
            .collect();
        for id in ids {
            if let Some(w) = waiters.remove(&id) {
                let _ = w.tx.send(Err(RequestError::DeliveryUnknown));
            }
        }
        drop(waiters);
        // A probe's dropped sender answers its caller "delivery unknown"
        // (`probe`).
        self.probes
            .lock()
            .expect("probes lock")
            .retain(|_, probe| probe.conn_id != conn_id);
    }

    /// Close a host's connection from the collector side. The host
    /// reconnects, and the handshake reconciles whatever was in doubt.
    pub fn disconnect(&self, host_id: &str) {
        if let Some(h) = self.hosts.lock().expect("hosts lock").get(host_id) {
            h.kicked.cancel();
        }
    }

    /// Close the host's connection and wait, at most `bound`, until its
    /// socket task has unregistered it: then nothing that connection reads
    /// can change the store any more. `true` once no connection is left.
    pub async fn disconnect_and_wait(&self, host_id: &str, bound: Duration) -> bool {
        let ended = {
            let hosts = self.hosts.lock().expect("hosts lock");
            let Some(h) = hosts.get(host_id) else {
                return true;
            };
            h.kicked.cancel();
            h.ended.clone()
        };
        tokio::time::timeout(bound, ended.cancelled()).await.is_ok()
    }

    /// Like `disconnect`, but only if `conn_id` is still the host's current
    /// connection.
    pub fn disconnect_conn(&self, host_id: &str, conn_id: u64) {
        if let Some(h) = self.hosts.lock().expect("hosts lock").get(host_id)
            && h.conn_id == conn_id
        {
            h.kicked.cancel();
        }
    }

    /// Hosts that are connected, reconciled and not kicked, sorted.
    pub fn connected_hosts(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .hosts
            .lock()
            .expect("hosts lock")
            .iter()
            .filter(|(_, h)| h.routable())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// The host's current connection, if it is reconciled and not kicked.
    pub fn routable_conn(&self, host_id: &str) -> Option<u64> {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .filter(|h| h.routable())
            .map(|h| h.conn_id)
    }

    /// The host is connected, reconciled and not kicked.
    pub(crate) fn ready_connection(&self, host_id: &str) -> Option<u64> {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .filter(|h| h.ready)
            .map(|h| h.conn_id)
    }
    pub fn is_ready(&self, host_id: &str) -> bool {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .is_some_and(HostConn::routable)
    }

    /// A live connection exists, including while its resend is reconciling.
    /// This is presence only; dispatch must still require `is_ready`.
    pub fn has_connection(&self, host_id: &str) -> bool {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .is_some_and(|host| !host.kicked.is_cancelled() && !host.tx.is_closed())
    }

    /// The host's current connection announced `capability`. A host that is
    /// not connected has none.
    pub fn has_capability(&self, host_id: &str, capability: Capability) -> bool {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .is_some_and(|h| h.capabilities.has(capability))
    }

    pub(super) fn ready_capabilities(&self, host_id: &str) -> Option<Capabilities> {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .filter(|host| host.routable())
            .map(|host| host.capabilities.clone())
    }

    /// A readiness/capability snapshot of the same current connection. An
    /// offline or unreconciled host cannot establish an unsupported capability.
    pub(crate) fn ready_capability(&self, host_id: &str, capability: Capability) -> Option<bool> {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .filter(|h| h.routable())
            .map(|h| h.capabilities.has(capability))
    }

    /// How the host's current connection isolates `agent`'s MCP servers
    /// (`hello.mcp_isolation`), with whether it announced `mcp_servers` at
    /// all; `None` if it is not connected. For plan 8e's delivery decision.
    /// A connection without `mcp_servers` isolates nothing, whatever its
    /// `hello` said: it would take no servers.
    pub fn mcp_isolation(&self, host_id: &str, agent: &str) -> Option<(bool, hennery_proto::frames::McpIsolation)> {
        self.hosts.lock().expect("hosts lock").get(host_id).map(|h| {
            let announced = h.capabilities.has(Capability::McpServers);
            let isolation = if announced {
                h.mcp_isolation.get(agent)
            } else {
                hennery_proto::frames::McpIsolation::None
            };
            (announced, isolation)
        })
    }

    pub fn delivery_supported(&self, host: &str, agent: &str, mode: &str) -> bool {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host)
            .filter(|h| h.routable())
            .is_some_and(|h| crate::mcp_source::delivery_supported(mode, &h.capabilities, h.mcp_isolation.get(agent)))
    }

    /// Send a frame nobody waits for (an answer: its verdict arrives as a
    /// fact, ACP core §4.6) to a host that is connected and reconciled.
    /// `false` if it is not: the frame then goes after its next handshake.
    pub fn notify(&self, host_id: &str, mut frame: CollectorFrame) -> bool {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            // Nothing that carries servers goes out unchecked, here either.
            .filter(|h| h.routable())
            .is_some_and(|h| {
                h.adapt_context(&mut frame);
                h.takes(&frame) && h.tx.send(frame).is_ok()
            })
    }

    /// Final transfer check uses the same hello and lock as frame handoff.
    pub fn notify_parent_transfer(&self, host_id: &str, source_agent: &str, mode: &str, frame: CollectorFrame) -> bool {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .filter(|h| {
                h.routable()
                    && h.capabilities.has(Capability::McpServers)
                    && crate::mcp_source::delivery_supported(mode, &h.capabilities, h.mcp_isolation.get(source_agent))
                    && h.takes(&frame)
            })
            .is_some_and(|h| h.tx.send(frame).is_ok())
    }

    /// This live hello map contains every configured runtime, including ones
    /// with no MCP isolation. It is an inventory, never a model allowlist.
    pub fn runtime_ids(&self, host_id: &str) -> Vec<String> {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .filter(|h| h.routable())
            .map(|h| h.mcp_isolation.0.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// A host's `agents` report (redesign 2026-12 §9.1) on connection
    /// `conn_id`: its launchable agents replace what the `hello` said of
    /// isolation and profiles, since a switch changed them without a new
    /// `hello`. Ignored for a connection that is not the host's current one.
    pub fn update_agents(&self, host_id: &str, conn_id: u64, agents: &[hennery_proto::frames::AgentReport]) {
        let mut hosts = self.hosts.lock().expect("hosts lock");
        let Some(host) = hosts.get_mut(host_id).filter(|h| h.conn_id == conn_id) else {
            return;
        };
        for report in agents {
            if report.launchable {
                host.mcp_isolation.0.insert(report.agent.clone(), report.mcp_isolation);
                host.runtime_profiles
                    .insert(report.agent.clone(), report.runtime_profile);
            } else {
                host.mcp_isolation.0.remove(&report.agent);
                host.runtime_profiles.remove(&report.agent);
            }
        }
    }

    /// Whether a probe of connection `conn_id` waits for `request_id`.
    pub fn probe_waiting(&self, conn_id: u64, request_id: &str) -> bool {
        self.probes
            .lock()
            .expect("probes lock")
            .get(request_id)
            .is_some_and(|p| p.conn_id == conn_id)
    }

    /// Read installed profile identity from the live connection, without probes.
    pub fn runtime_profile(
        &self,
        host_id: &str,
        agent: &str,
    ) -> Option<hennery_proto::delegation_host::RuntimeProfile> {
        self.hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .filter(|h| h.routable())
            .and_then(|h| h.runtime_profiles.get(agent))
            .copied()
    }

    /// Send a request and wait until the outboxed fact carrying `request_id`
    /// is ingested (`resolve`), the host rejects it (`reject`), the
    /// connection drops, or `timeout` passes.
    pub async fn request(
        &self,
        host_id: &str,
        request_id: &str,
        frame: CollectorFrame,
        timeout: Duration,
    ) -> Result<SessionBody, RequestError> {
        self.wait(host_id, request_id, CompletedBy::Request, None, frame, timeout)
            .await
    }

    /// Like `request`, for a request whose store change `undo` reverts if
    /// the host rejects it (`take_rejected`).
    pub async fn request_with_undo(
        &self,
        host_id: &str,
        request_id: &str,
        frame: CollectorFrame,
        timeout: Duration,
        undo: Undo,
    ) -> Result<SessionBody, RequestError> {
        self.wait(host_id, request_id, CompletedBy::Request, Some(undo), frame, timeout)
            .await
    }

    /// Like `request`, for requests completed by a fact that names only the
    /// session (`resolve_session`). Rejections still match `request_id`.
    pub async fn request_for_session(
        &self,
        host_id: &str,
        request_id: &str,
        session_id: &str,
        frame: CollectorFrame,
        timeout: Duration,
    ) -> Result<SessionBody, RequestError> {
        let completed_by = CompletedBy::Session(session_id.to_string());
        self.wait(host_id, request_id, completed_by, None, frame, timeout).await
    }

    /// Like `request`, for a request completed by the end of `turn_id`
    /// within `session_id` (`resolve_turn`), whatever its outcome.
    /// Rejections still match `request_id`.
    pub async fn request_for_turn(
        &self,
        host_id: &str,
        request_id: &str,
        session_id: &str,
        turn_id: &str,
        frame: CollectorFrame,
        timeout: Duration,
    ) -> Result<SessionBody, RequestError> {
        let completed_by = CompletedBy::Turn {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
        };
        self.wait(host_id, request_id, completed_by, None, frame, timeout).await
    }

    async fn wait(
        &self,
        host_id: &str,
        request_id: &str,
        completed_by: CompletedBy,
        undo: Option<Undo>,
        mut frame: CollectorFrame,
        timeout: Duration,
    ) -> Result<SessionBody, RequestError> {
        let Some(expected) = ExpectedReply::from_frame(&frame) else {
            return Err(RequestError::Rejected {
                code: "not_a_request".into(),
                message: "not a session request".into(),
            });
        };
        let (tx, mut rx) = oneshot::channel();
        // Registered before the frame leaves, so a fast answer finds it; the
        // hosts lock is held throughout so the connection cannot change in
        // between (lock order: hosts, then waiters, as in `unregister`).
        let (conn_id, kicked) = {
            let hosts = self.hosts.lock().expect("hosts lock");
            let Some(host) = hosts.get(host_id).filter(|h| h.routable()) else {
                return Err(RequestError::NotConnected);
            };
            host.adapt_context(&mut frame);
            if !host.takes(&frame) {
                // An MCP refusal is reported as MCP; the hook sets' only
                // when the servers would have gone out.
                return Err(if host.takes_mcp(&frame) && host.refuses_hooks(&frame) {
                    RequestError::HookSetsUnsupported
                } else if frame.mcp_delivery().is_some_and(|mcp| mcp.source_policy.is_some()) {
                    RequestError::McpSourceUnsupported
                } else {
                    RequestError::McpUndeliverable
                });
            }
            self.waiters.lock().expect("waiters lock").insert(
                request_id.to_string(),
                Waiter {
                    conn_id: host.conn_id,
                    completed_by,
                    expected,
                    undo,
                    tx,
                },
            );
            if host.tx.send(frame).is_err() {
                self.waiters.lock().expect("waiters lock").remove(request_id);
                return Err(RequestError::NotConnected);
            }
            (host.conn_id, host.kicked.clone())
        };
        // The deadline belongs to the hub, not to this future: the handler
        // awaiting it is dropped when its client disconnects, and a host
        // that never answers must still lose its connection and its waiter.
        let watchdog = tokio::spawn(expire(
            self.waiters.clone(),
            host_id.to_string(),
            request_id.to_string(),
            conn_id,
            kicked,
            timeout,
        ));
        let result = tokio::time::timeout(timeout, &mut rx).await;
        watchdog.abort();
        match result {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err(RequestError::DeliveryUnknown),
            Err(_elapsed) => {
                // Whoever removes the entry answers it. If a fact, a
                // rejection or the watchdog took it just now, its answer is
                // on the way: a rejection's undo is already in the store.
                if self.waiters.lock().expect("waiters lock").remove(request_id).is_none() {
                    return rx.await.unwrap_or(Err(RequestError::DeliveryUnknown));
                }
                // Every timeout is at least the read deadline, so a live
                // connection that produced neither the fact nor a rejection
                // is not to be trusted: drop it, and the next handshake
                // reconciles this request (ACP core §3.4).
                tracing::warn!(%host_id, %request_id, "request timed out; dropping the host connection");
                self.disconnect_conn(host_id, conn_id);
                Err(RequestError::DeliveryUnknown)
            }
        }
    }

    pub async fn work_github(
        &self,
        host: &str,
        read: hennery_proto::github::WorkGithubRead,
        variables: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let request_id = uuid::Uuid::now_v7().to_string();
        let frame = CollectorFrame::WorkGithubRead {
            request_id: request_id.clone(),
            read,
            variables,
        };
        match self.probe(host, &request_id, frame, Duration::from_secs(55)).await {
            Ok(HostFrame::WorkGithubResult { result, .. }) => Ok(result),
            Err(RequestError::Rejected { code, .. }) => match code.as_str() {
                "busy" => anyhow::bail!("host_github_busy"),
                "source_limit"
                | "source_auth"
                | "source_temporary"
                | "source_changed"
                | "isolation_unavailable"
                | "lease_expired" => anyhow::bail!(code),
                _ => anyhow::bail!("host_github_unavailable"),
            },
            Err(RequestError::Busy) => anyhow::bail!("host_github_busy"),
            _ => anyhow::bail!("host_github_unavailable"),
        }
    }

    /// Send a probe (ACP core §3.3) and wait for its reply: the frame
    /// carrying `request_id` that the same connection sends back
    /// (`probe_reply`), its rejection (`probe_rejected`), the connection's
    /// end, or `timeout`. A timeout answers `DeliveryUnknown` but keeps the
    /// connection: a probe changes no state, so there is nothing for a
    /// reconnect to reconcile (decision 1). Dropping this future removes
    /// the probe, so a reply that comes after it is dropped.
    ///
    /// The connection is chosen once, under the hosts lock: it must be
    /// reconciled and have the capability the probe needs, and the frame
    /// goes out on that same connection (the review's A5).
    pub async fn probe(
        &self,
        host_id: &str,
        request_id: &str,
        frame: CollectorFrame,
        timeout: Duration,
    ) -> Result<HostFrame, RequestError> {
        let (tx, rx) = oneshot::channel();
        let cancel_catalog = matches!(&frame, CollectorFrame::ProbeCatalog { .. });
        // Lock order: hosts, then probes, as for the waiters (`wait`).
        let cancel_work = matches!(
            &frame,
            CollectorFrame::WorkGithubRead {
                read: hennery_proto::github::WorkGithubRead::IsolatedLock { .. }
                    | hennery_proto::github::WorkGithubRead::IsolatedRefresh { .. },
                ..
            }
        );
        let (conn_id, cancel_tx) = {
            let hosts = self.hosts.lock().expect("hosts lock");
            let Some(host) = hosts.get(host_id).filter(|h| h.routable()) else {
                return Err(RequestError::NotConnected);
            };
            // A frame that is not a probe has no reply to wait for here: it
            // is a caller's bug, refused before anything is sent.
            let Ok(needed) = frame.probe_capability() else {
                tracing::error!(%host_id, %request_id, "Hub::probe given a frame that is not a probe");
                return Err(RequestError::Rejected {
                    code: "not_a_probe".into(),
                    message: "not a probe".into(),
                });
            };
            if needed.is_some_and(|needed| !host.capabilities.has(needed)) {
                return Err(RequestError::Unsupported);
            }
            let mut probes = self.probes.lock().expect("probes lock");
            // A request id in use would hand its reply to the wrong caller.
            if probes.contains_key(request_id) {
                return Err(RequestError::Busy);
            }
            if probes.values().filter(|p| p.conn_id == host.conn_id).count() >= MAX_PROBES {
                return Err(RequestError::Busy);
            }
            probes.insert(
                request_id.to_string(),
                Probe {
                    conn_id: host.conn_id,
                    tx,
                },
            );
            drop(probes);
            if host.tx.send(frame).is_err() {
                self.probes.lock().expect("probes lock").remove(request_id);
                return Err(RequestError::NotConnected);
            }
            // Legacy CatalogProbe hosts finish at their own bounded timeout;
            // never send them a frame they did not advertise.
            (
                host.conn_id,
                (cancel_work || (cancel_catalog && host.capabilities.has(Capability::CatalogProbeCancel)))
                    .then(|| host.tx.clone()),
            )
        };
        let _gone = ProbeGuard {
            probes: &self.probes,
            request_id,
            conn_id,
            cancel_tx,
            cancel_work,
        };
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(answer)) => answer,
            // The connection ended (`unregister`).
            Ok(Err(_)) => Err(RequestError::DeliveryUnknown),
            Err(_elapsed) => {
                tracing::info!(%host_id, %request_id, "probe unanswered; the connection is kept");
                Err(RequestError::DeliveryUnknown)
            }
        }
    }

    /// The host connection `conn_id` sent a probe reply (`frame` is one,
    /// `HostFrame::probe_request_id`): answer the probe it names, if that
    /// probe went out on this connection and is still waiting. Otherwise
    /// (late, from another connection, or never asked) it is logged and
    /// dropped.
    pub fn probe_reply(&self, host_id: &str, conn_id: u64, frame: HostFrame) {
        let Some(request_id) = frame.probe_request_id() else {
            tracing::warn!(%host_id, "not a probe reply; dropped");
            return;
        };
        match self.take_probe(conn_id, request_id) {
            Some(probe) => {
                let _ = probe.tx.send(Ok(frame));
            }
            None => tracing::info!(%host_id, ?request_id, "dropping a probe reply nobody waits for"),
        }
    }

    /// The host connection `conn_id` rejected `request_id`: if that is a
    /// probe of this connection, answer it `Rejected` and say so. `false`
    /// leaves the rejection to the session waiters.
    pub fn probe_rejected(&self, conn_id: u64, request_id: &str, code: &str, message: &str) -> bool {
        let Some(probe) = self.take_probe(conn_id, request_id) else {
            return false;
        };
        let _ = probe.tx.send(Err(RequestError::Rejected {
            code: code.to_string(),
            message: message.to_string(),
        }));
        true
    }

    fn take_probe(&self, conn_id: u64, request_id: &str) -> Option<Probe> {
        let mut probes = self.probes.lock().expect("probes lock");
        if probes.get(request_id).is_some_and(|p| p.conn_id == conn_id) {
            probes.remove(request_id)
        } else {
            None
        }
    }

    /// Probes still waiting for their reply.
    pub fn pending_probes(&self) -> usize {
        self.probes.lock().expect("probes lock").len()
    }

    pub fn resolve(&self, conn_id: u64, session_id: &str, request_id: &str, fact: SessionBody) {
        let mut waiters = self.waiters.lock().expect("waiters lock");
        if waiters.get(request_id).is_some_and(|w| {
            w.conn_id == conn_id
                && matches!(w.completed_by, CompletedBy::Request)
                && w.expected.matches(session_id, &fact)
        }) && let Some(w) = waiters.remove(request_id)
        {
            let _ = w.tx.send(Ok(fact));
        }
    }

    /// Resolve every waiter registered with `request_for_session` for
    /// `session_id`.
    pub fn resolve_session(&self, conn_id: u64, session_id: &str, fact: SessionBody) {
        self.resolve_where(
            conn_id,
            session_id,
            |by| matches!(by, CompletedBy::Session(s) if s == session_id),
            fact,
        );
    }

    /// Resolve every waiter registered with `request_for_turn` for `turn_id`
    /// within `session_id`. A turn_id that matches under a different
    /// session (however that came to be) resolves nothing (final review
    /// M1).
    pub fn resolve_turn(&self, conn_id: u64, session_id: &str, turn_id: &str, fact: SessionBody) {
        self.resolve_where(
            conn_id,
            session_id,
            |by| matches!(by, CompletedBy::Turn { session_id: s, turn_id: t } if s == session_id && t == turn_id),
            fact,
        );
    }

    fn resolve_where(
        &self,
        conn_id: u64,
        session_id: &str,
        completes: impl Fn(&CompletedBy) -> bool,
        fact: SessionBody,
    ) {
        let mut waiters = self.waiters.lock().expect("waiters lock");
        let ids: Vec<String> = waiters
            .iter()
            .filter(|(_, w)| {
                w.conn_id == conn_id && w.expected.matches(session_id, &fact) && completes(&w.completed_by)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for id in ids {
            if let Some(w) = waiters.remove(&id) {
                let _ = w.tx.send(Ok(fact.clone()));
            }
        }
    }

    /// Take the waiter of a request the host rejected out of the hub. From
    /// here on nothing else can answer it (not its timeout, not the
    /// watchdog), so the caller applies the undo, then `answer`s, and the
    /// store and the HTTP answer always agree (decision 6). The waiter
    /// outlives an HTTP handler that was dropped mid-request.
    /// A foreign connection leaves it and its watchdog untouched.
    pub fn take_rejected(&self, conn_id: u64, request_id: &str) -> Option<Rejection> {
        let mut waiters = self.waiters.lock().expect("waiters lock");
        if !waiters.get(request_id).is_some_and(|w| w.conn_id == conn_id) {
            return None;
        }
        let w = waiters.remove(request_id)?;
        Some(Rejection { undo: w.undo, tx: w.tx })
    }

    pub fn reject(&self, conn_id: u64, request_id: &str, code: String, message: String) {
        if let Some(rejection) = self.take_rejected(conn_id, request_id) {
            rejection.answer(code, message);
        }
    }

    /// An outboxed failure answers only a start/resume on this connection
    /// and session. A direct Error instead uses `take_rejected`.
    pub fn reject_start(&self, conn_id: u64, session_id: &str, request_id: &str, code: String, message: String) {
        let mut waiters = self.waiters.lock().expect("waiters lock");
        if waiters.get(request_id).is_some_and(|w| {
            w.conn_id == conn_id
                && w.expected.session_id == session_id
                && matches!(w.completed_by, CompletedBy::Request)
                && matches!(w.expected.kind, ReplyKind::Start)
        }) && let Some(w) = waiters.remove(request_id)
        {
            let _ = w.tx.send(Err(RequestError::Rejected { code, message }));
        }
    }

    /// Requests still waiting for their answer.
    pub fn pending_requests(&self) -> usize {
        self.waiters.lock().expect("waiters lock").len()
    }

    pub fn publish(&self, event: EventDto) {
        let _ = self.events.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EventDto> {
        self.events.subscribe()
    }
}

/// Removes a probe whose caller is gone: answered, timed out, or dropped
/// with its HTTP handler.
struct ProbeGuard<'a> {
    probes: &'a Mutex<HashMap<String, Probe>>,
    request_id: &'a str,
    conn_id: u64,
    cancel_tx: Option<mpsc::UnboundedSender<CollectorFrame>>,
    cancel_work: bool,
}

impl Drop for ProbeGuard<'_> {
    fn drop(&mut self) {
        let mut probes = self.probes.lock().expect("probes lock");
        if probes.get(self.request_id).is_some_and(|p| p.conn_id == self.conn_id) {
            probes.remove(self.request_id);
            if let Some(tx) = &self.cancel_tx {
                let request_id = self.request_id.into();
                let _ = tx.send(if self.cancel_work {
                    CollectorFrame::CancelWorkCheck { request_id }
                } else {
                    CollectorFrame::CancelCatalogProbe { request_id }
                });
            }
        }
    }
}

/// A waiter taken out of the hub by a host rejection (`Hub::take_rejected`).
pub struct Rejection {
    undo: Option<Undo>,
    tx: oneshot::Sender<Result<SessionBody, RequestError>>,
}

impl Rejection {
    /// What the request changed in the store, to revert first.
    pub fn undo(&self) -> Option<&Undo> {
        self.undo.as_ref()
    }

    /// Answer the request's caller, if it is still there.
    pub fn answer(self, code: String, message: String) {
        let _ = self.tx.send(Err(RequestError::Rejected { code, message }));
    }

    /// Answer the request's caller as delivery-unknown, for when applying
    /// this rejection's undo failed: the store no longer agrees with the
    /// rejection it was supposed to reflect, so the caller must not be told
    /// `Rejected` — that would say the store and the answer agree when they
    /// do not. The socket task drops the connection right after this, same
    /// as any other request whose outcome is not known.
    pub fn delivery_unknown(self) {
        let _ = self.tx.send(Err(RequestError::DeliveryUnknown));
    }
}

/// One waiter's deadline, owned by the hub. If the waiter is still there
/// for the same connection when `timeout` has passed, nobody answered it:
/// it is removed, its caller (if any) hears "delivery unknown", and the
/// connection is dropped so the next handshake reconciles the request
/// (ACP core §3.4). Idempotent with the handler's own timeout: whichever
/// removes the entry acts.
async fn expire(
    waiters: Arc<Mutex<HashMap<String, Waiter>>>,
    host_id: String,
    request_id: String,
    conn_id: u64,
    kicked: CancellationToken,
    timeout: Duration,
) {
    tokio::time::sleep(timeout).await;
    let expired = {
        let mut waiters = waiters.lock().expect("waiters lock");
        match waiters.get(&request_id) {
            Some(w) if w.conn_id == conn_id => waiters.remove(&request_id),
            _ => None,
        }
    };
    if let Some(w) = expired {
        tracing::warn!(%host_id, %request_id, "request timed out with no handler left; dropping the host connection");
        kicked.cancel();
        let _ = w.tx.send(Err(RequestError::DeliveryUnknown));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use std::sync::{TryLockError, mpsc as sync_mpsc};
    use std::time::Instant;

    #[test]
    fn runtime_profiles_are_scoped_to_the_ready_connection() {
        use hennery_proto::delegation_host::RuntimeProfile;
        let hub = Hub::new();
        let (tx, _first_rx) = mpsc::unbounded_channel();
        let registration = hub
            .register_with_profiles(
                "host",
                tx,
                Capabilities::default(),
                AgentIsolation::default(),
                [("alias".into(), RuntimeProfile::Codex)].into(),
            )
            .unwrap();
        assert_eq!(hub.runtime_profile("host", "alias"), None);
        hub.mark_ready("host", registration.conn_id);
        assert_eq!(hub.runtime_profile("host", "alias"), Some(RuntimeProfile::Codex));
        assert_eq!(hub.runtime_profile("host", "absent"), None);
        hub.unregister("host", registration.conn_id);
        assert_eq!(hub.runtime_profile("host", "alias"), None);
        let (tx, _second_rx) = mpsc::unbounded_channel();
        let old_host = hub
            .register("host", tx, Capabilities::default(), AgentIsolation::default())
            .unwrap();
        hub.mark_ready("host", old_host.conn_id);
        assert_eq!(
            hub.runtime_profile("host", "alias"),
            None,
            "older connection must not inherit stale profile metadata"
        );
    }

    #[test]
    fn offline_presumption_and_reconnect_must_finish() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .create_session("s", "offline", "fake", "/project", "hat", None)
            .unwrap();
        store
            .ingest("s", 1, &SessionBody::session_started("start", "agent"))
            .unwrap();
        let hub = Arc::new(Hub::new());
        store.set_idle_hub(&hub);
        store.flush_idle_holds(&hub).unwrap();

        let (entered_tx, entered_rx) = sync_mpsc::channel();
        let (go_tx, go_rx) = sync_mpsc::channel();
        let (done_tx, done_rx) = sync_mpsc::channel();
        let offline_hub = hub.clone();
        let offline_store = store.clone();
        let offline = std::thread::spawn(move || {
            let events = offline_hub.if_offline_since("offline", None, || {
                entered_tx.send(()).unwrap();
                go_rx.recv().unwrap();
                offline_store.presume_parked("offline").unwrap()
            });
            done_tx.send(events.unwrap().len()).unwrap();
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let reconnect_hub = hub.clone();
        let (started_tx, started_rx) = sync_mpsc::channel();
        let reconnect = std::thread::spawn(move || {
            let (tx, rx) = mpsc::unbounded_channel();
            started_tx.send(()).unwrap();
            let registered = reconnect_hub.register("offline", tx, Capabilities::default(), AgentIsolation::default());
            (registered.unwrap(), rx)
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Force the old inverse order if it exists: registration takes hosts
        // and then waits for the offline callback's last_conn lock. With the
        // correct order it waits for last_conn without retaining hosts. Give
        // the started thread a bounded scheduling window in that case.
        let until = Instant::now() + Duration::from_millis(500);
        loop {
            match hub.hosts.try_lock() {
                Err(TryLockError::WouldBlock) => break,
                Err(TryLockError::Poisoned(_)) => panic!("hosts poisoned"),
                Ok(guard) => drop(guard),
            }
            if Instant::now() >= until {
                break;
            }
            std::thread::yield_now();
        }
        go_tx.send(()).unwrap();
        assert_eq!(
            done_rx.recv_timeout(Duration::from_secs(5)),
            Ok(1),
            "offline Store publication deadlocked against reconnect registration"
        );
        offline.join().unwrap();
        let (registration, _rx) = reconnect.join().unwrap();
        assert!(store.find_session("s").unwrap().unwrap().presumed_parked);
        assert!(
            hub.if_offline_since("offline", None, || panic!("stale timer ran after reconnect"))
                .is_none()
        );
        hub.mark_ready("offline", registration.conn_id);
        assert!(hub.is_ready("offline"));
    }
}
