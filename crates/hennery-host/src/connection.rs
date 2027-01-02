//! The host's connection to the collector (ACP core §2, §5).
//!
//! Adapters belong to the host process, not to this connection: a dropped
//! socket only ends `connect_once`; session actors keep running and keep
//! writing to the outbox, which is resent on the next connection.

use crate::agent_home::Registry;
use crate::forget::{Forget, ForgetContext};
use crate::identity::HostKey;
use crate::outbox::Outbox;
use crate::profile::Profile;
use crate::projects::Probes;
use crate::session::{
    self, AgentCommand, Answer, Attach, HomeRecorder, Launch, SessionCmd, SessionHandle, SessionOptions,
};
use crate::skills_sync::SkillSync;
use crate::uplink::Uplink;
use anyhow::{Context, Result, bail};
use futures::{SinkExt, StreamExt};
use hennery_proto::PROTOCOL_VERSION;
use hennery_proto::frames::{
    AgentIsolation, AttachedSession, Capabilities, Capability, CollectorFrame, ForgetReason, HostFrame, McpDelivery,
    SessionConfig,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// The largest frame or message the host reads (ACP core §11), as the
/// collector does: a prompt with 16 MiB of images is about 21.4 MiB of
/// JSON, past tungstenite's default 16 MiB frame.
const MAX_FRAME: usize = 32 << 20;

#[derive(Debug, Clone)]
pub struct HostConfig {
    /// e.g. `ws://127.0.0.1:7117/api/hosts/ws`
    pub collector_url: String,
    pub trust: crate::transport::CollectorTrust,
    pub host_id: String,
    /// The key this host paired with; it signs every `hello` (ACP core §3.5).
    pub key: HostKey,
    pub data_dir: PathBuf,
    /// The agents this host launches, with each one's profile (ACP core
    /// §6) and the Codex CLI a forget runs `app-server` from (plan 9d
    /// decision 9): a fixed list for `--agent` commands, else the
    /// installed set's, switched by the owner while the host runs
    /// (redesign 2026-12 §9.1).
    pub roster: crate::roster::Roster,
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
    pub ping_interval: Duration,
    pub read_timeout: Duration,
    /// Idle reaper window (ACP core §4.7); zero turns the reaper off.
    pub idle_timeout: Duration,
    /// Bound on the TCP + WebSocket handshake of one connection attempt.
    pub connect_timeout: Duration,
    /// A connection that stays up this long resets the reconnect backoff,
    /// even if nothing was acked (an idle host sends nothing to ack).
    pub healthy_after: Duration,
    /// Where projects are enumerated, and browsing is allowed (ACP core §7):
    /// absolute, as configured (`projects::workspace_roots`). Reported in
    /// `hello`.
    pub workspace_roots: Vec<PathBuf>,
    /// The host user's home directory (`projects::home_dir`): browsing is
    /// allowed under it too. None unless set, so no test reads the real one;
    /// `hennery host run` sets it.
    pub home: Option<PathBuf>,
    /// `git` for the sessions' git probe (ACP core §7), found on `PATH` once,
    /// when the host starts; `None`: no `git_state`.
    pub git: Option<PathBuf>,
    /// Shared repository identities, cached across session actors and reconnects.
    pub project_roots: Arc<crate::git::ProjectRoots>,
    /// The environment the agents' directories are found in (skills spec §6):
    /// the process's, unless a test sets its own.
    pub agent_env: Vec<(String, String)>,
}

impl HostConfig {
    pub fn new(collector_url: impl Into<String>, host_id: impl Into<String>, key: HostKey, data_dir: PathBuf) -> Self {
        Self {
            collector_url: collector_url.into(),
            trust: Default::default(),
            host_id: host_id.into(),
            key,
            data_dir,
            roster: crate::roster::Roster::default(),
            reconnect_min: Duration::from_millis(500),
            reconnect_max: Duration::from_secs(30),
            ping_interval: Duration::from_secs(15),
            read_timeout: Duration::from_secs(45),
            idle_timeout: session::IDLE_TIMEOUT,
            connect_timeout: Duration::from_secs(10),
            healthy_after: Duration::from_secs(60),
            workspace_roots: Vec::new(),
            home: None,
            git: crate::git::find_git(),
            project_roots: Arc::default(),
            agent_env: std::env::vars().collect(),
        }
    }

    /// `hello.workspace_roots`: the roots as configured.
    pub fn reported_roots(&self) -> Vec<String> {
        self.workspace_roots
            .iter()
            .filter_map(|root| root.to_str().map(str::to_string))
            .collect()
    }

    /// The profile of `agent` (`Generic` unless listed).
    pub fn profile(&self, agent: &str) -> Profile {
        self.roster.profile(agent)
    }

    /// `hello.mcp_isolation`: every configured agent, isolated or not.
    pub fn mcp_isolation(&self) -> AgentIsolation {
        self.roster.mcp_isolation()
    }

    /// Options for every session actor this host spawns.
    pub fn session_options(&self) -> SessionOptions {
        SessionOptions {
            files_root: Some(self.data_dir.join("session-files")),
            idle_timeout: (!self.idle_timeout.is_zero()).then_some(self.idle_timeout),
            git: self.git.clone(),
            project_roots: Some(self.project_roots.clone()),
            ..SessionOptions::default()
        }
    }
}

/// The host's session actors, by session id.
#[derive(Default)]
struct SessionMap {
    handles: HashMap<String, SessionHandle>,
    /// Effective true states outlive connections and actors. A hold may
    /// arrive before attachment; false removes it rather than accumulating
    /// entries for every unheld session this host has ever seen.
    idle_holds: HashSet<String>,
    /// Collector override retained across reconnects and actor restarts.
    idle_timeout_secs: Option<u32>,
    /// The agent of each session attached on this host, for what its
    /// start says of the agent's sign-in (redesign 2026-12 §9.1).
    agents: HashMap<String, String>,
    /// Set by host shutdown when it takes `handles`: from then on no actor
    /// is spawned. A start or resume that was waiting behind an ending actor
    /// would otherwise attach an adapter that shutdown never sees, and that
    /// the runtime then SIGKILLs without its grace.
    closing: bool,
    /// Agent session ids a forget is removing right now, and how many
    /// forgets each (plan 9d B7): no actor attaches one meanwhile.
    forgetting: HashMap<String, usize>,
}

type Sessions = Arc<Mutex<SessionMap>>;

/// Run the host forever, reconnecting with exponential backoff — except that
/// this returns `Err` the moment the collector says this host is revoked,
/// after stopping every adapter it runs.
pub async fn run(cfg: HostConfig) -> Result<()> {
    run_until(cfg, std::future::pending()).await
}

/// Run the host until `shutdown` resolves.
pub async fn run_until(cfg: HostConfig, shutdown: impl Future<Output = ()>) -> Result<()> {
    let transport = crate::transport::CollectorTransport::new(
        crate::transport::CollectorEndpoint::stored(&cfg.collector_url)?,
        cfg.trust.clone(),
    )?;
    // Before the first adapter (smoke test #1, F3); a no-op once made.
    crate::adapter::prepare_death_pipe().context("the adapters' death pipe")?;
    std::fs::create_dir_all(&cfg.data_dir)?;
    let outbox = Outbox::open(&cfg.data_dir.join(crate::outbox::FILE))?;
    let (uplink, mut replies) = Uplink::new(outbox);
    cfg.roster.attach(uplink.clone());
    // A program switched on behind its pin is downloaded now, in the
    // background; the start does not wait for it (redesign 2026-12 §9.1).
    cfg.roster.start_upgrades();
    // Where each session's agent keeps its data (plan 9d B1).
    let homes = Arc::new(crate::agent_home::Registry::open(
        &cfg.data_dir.join(crate::agent_home::FILE),
    )?);
    // Skill delivery: the store, and the environment the agents' skill
    // directories are found in at each sync.
    let skills = Arc::new(crate::skills_sync::SkillSync::new(
        crate::skills::Store::open(&cfg.data_dir)?,
        cfg.agent_env.clone(),
    ));
    let sessions: Sessions = Arc::new(Mutex::new(SessionMap::default()));
    // Outlives each connection, so its bounds hold across reconnects.
    let probes = Probes::default();
    // A program that lands switched on is probed once for its sign-in,
    // with the same probe as "Check again" (redesign 2026-12 §9.1).
    {
        let (catalogs, roster) = (probes.catalog.clone(), cfg.roster.clone());
        let cwd = cfg.home.clone().unwrap_or_else(|| cfg.data_dir.clone());
        cfg.roster.on_installed(Arc::new(move |agent, command, profile| {
            let (catalogs, roster, cwd) = (catalogs.clone(), roster.clone(), cwd.clone());
            tokio::spawn(async move {
                match catalogs.operator_catalog(&agent, command, profile, cwd).await {
                    Ok(_) => roster.auth_seen(&agent, hennery_proto::frames::AgentAuth::Ok),
                    Err(error) if error.to_string() == "auth_required" => {
                        roster.auth_seen(&agent, hennery_proto::frames::AgentAuth::Missing)
                    }
                    Err(error) => tracing::warn!(%agent, %error, "the sign-in check after the install did not answer"),
                }
            });
        }));
    }
    // Ends only when the collector says this host is revoked.
    let serve = async {
        let mut backoff = cfg.reconnect_min;
        loop {
            let mut retry_after = None;
            if let Err(err) = connect_once(
                (&cfg, &transport),
                &uplink,
                &sessions,
                &probes,
                &homes,
                &skills,
                &mut replies,
                &mut backoff,
            )
            .await
            {
                if let Some(crate::transport::TransportFailure(crate::transport::Stage::Upgrade {
                    retry_after: retry,
                    ..
                })) = err.downcast_ref::<crate::transport::TransportFailure>()
                {
                    retry_after = *retry;
                }
                if revoked(&err) {
                    return err;
                }
                if err
                    .downcast_ref::<HelloRejected>()
                    .is_some_and(|r| r.code == "bad_proof")
                {
                    tracing::warn!(
                        error = %err,
                        data_dir = %cfg.data_dir.display(),
                        "the collector does not know this host's key; if it should be paired anew, remove host.key and host.toml from the data directory and run `hennery host join`"
                    );
                } else {
                    tracing::warn!(error = %err, "collector connection ended");
                }
            }
            // The collector that asked for the agents is gone: nothing is
            // queued for the next one until it asks itself.
            cfg.roster.new_connection();
            let sample = jitter_sample(backoff, cfg.reconnect_min);
            tokio::time::sleep(reconnect_delay(backoff, cfg.reconnect_min, sample, retry_after)).await;
            backoff = (backoff * 2).min(cfg.reconnect_max);
        }
    };
    let revocation = tokio::select! {
        err = serve => Some(err),
        _ = shutdown => None,
    };
    // A revoked host stops every adapter it runs (ACP core §3.5), the same
    // way a shutdown does.
    shut_down(&sessions, cfg.session_options().kill_grace + Duration::from_secs(1)).await;
    match revocation {
        Some(err) => Err(err.context("this host was revoked; pair it again with `hennery host join`")),
        None => Ok(()),
    }
}

/// A `hello_error` (ACP core §3.3): the collector refused this host's
/// `hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloRejected {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for HelloRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = match self.code.as_str() {
            "revoked" => "revoked",
            "bad_proof" => "bad_proof",
            "already_connected" => "already_connected",
            "protocol_mismatch" => "protocol_mismatch",
            _ => "unrecognized refusal",
        };
        write!(f, "hello rejected: {code}")
    }
}

impl std::error::Error for HelloRejected {}

/// Whether `err` is the collector saying this host is revoked.
pub fn revoked(err: &anyhow::Error) -> bool {
    err.downcast_ref::<HelloRejected>().is_some_and(|r| r.code == "revoked")
}

/// What the collector makes of a stored pairing (`hennery host join`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// It accepts the key.
    Accepted,
    /// It accepts the key, and another connection with it is live: the host
    /// itself, or a copy of its data directory (`already_connected`).
    Connected,
    Revoked,
    /// It does not know this host, or not with this key.
    Unknown,
}

/// Bound on each step of a probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Ask the collector whether it still accepts this host's key: one `hello`
/// with nothing attached, then the connection is closed.
///
/// A successful probe still passes the collector's proof check like any
/// other `hello`, so for the moment the socket is open it briefly registers
/// this host id as connected (ACP core §4.3) before the probe closes it —
/// the real host reconnecting at the same moment sees `already_connected`
/// rather than being displaced by a probe that never sends `resend_complete`
/// and holds nothing open.
pub async fn probe(collector_url: &str, host_id: &str, key: &HostKey) -> Result<Standing> {
    let transport = crate::transport::CollectorTransport::new(
        crate::transport::CollectorEndpoint::stored(collector_url)?,
        Default::default(),
    )?;
    probe_transport(&transport, host_id, key).await
}
pub async fn probe_transport(
    transport: &crate::transport::CollectorTransport,
    host_id: &str,
    key: &HostKey,
) -> Result<Standing> {
    // No roots: the collector stores them only from a reconciled
    // connection, which a probe never becomes (decision 7).
    let (mut sink, _stream, answer) = handshake(
        transport,
        host_id,
        key,
        Announce::default(),
        || Ok(Vec::new()),
        PROBE_TIMEOUT,
        PROBE_TIMEOUT,
    )
    .await?;
    let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
    Ok(match answer {
        CollectorFrame::HelloAck { .. } => Standing::Accepted,
        // Refused only after the proof checked out (ACP core §3.5).
        CollectorFrame::HelloError { code, .. } if code == "already_connected" => Standing::Connected,
        CollectorFrame::HelloError { code, .. } if code == "revoked" => Standing::Revoked,
        CollectorFrame::HelloError { code, .. } if code == "bad_proof" => Standing::Unknown,
        CollectorFrame::HelloError { code, message } => return Err(HelloRejected { code, message }.into()),
        _ => bail!("unexpected collector hello response"),
    })
}

type WsSink = futures::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    Message,
>;
type WsStream = futures::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>;

/// Connect, send a `hello` signed over this connection's nonce (ACP core
/// §3.5), and read the collector's answer. `attached` is read once the
/// socket is up, right before the `hello` goes out.
/// What a `hello` reports of the host's configuration: nothing for a
/// probe.
#[derive(Default)]
struct Announce {
    workspace_roots: Vec<String>,
    mcp_isolation: AgentIsolation,
    runtime_profiles: std::collections::BTreeMap<String, hennery_proto::delegation_host::RuntimeProfile>,
}

async fn handshake(
    transport: &crate::transport::CollectorTransport,
    host_id: &str,
    key: &HostKey,
    announce: Announce,
    attached: impl FnOnce() -> Result<Vec<AttachedSession>>,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> Result<(WsSink, WsStream, CollectorFrame)> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME))
        .max_frame_size(Some(MAX_FRAME));
    let (ws, nonce, authenticate_first) = tokio::time::timeout(connect_timeout, transport.websocket_negotiated(config))
        .await
        .map_err(|_| anyhow::anyhow!("no WebSocket handshake within {connect_timeout:?}"))?
        .context("connect to collector")?;
    // The proof is over this connection's nonce, so it cannot be replayed on
    // another one. Without one there is nothing to sign.
    let (mut sink, mut stream) = ws.split();
    if authenticate_first {
        send(
            &mut sink,
            &HostFrame::Authenticate {
                protocol_version: PROTOCOL_VERSION.into(),
                host_id: host_id.into(),
                proof: key.sign_hello(&nonce, host_id, PROTOCOL_VERSION),
            },
        )
        .await?;
    }
    send(
        &mut sink,
        &HostFrame::Hello {
            protocol_version: PROTOCOL_VERSION.into(),
            host_version: env!("CARGO_PKG_VERSION").into(),
            host_id: host_id.to_string(),
            proof: key.sign_hello(&nonce, host_id, PROTOCOL_VERSION),
            // Every hennery host can park, take images (a session whose
            // agent offers none refuses them, plan 6a decision 2) and serve
            // the project picker (browsing under home works without roots).
            // `mcp_servers`: it passes a session's servers, isolated as
            // `mcp_isolation` says, and refuses those it cannot isolate
            // (plan 8c).
            capabilities: Capabilities({
                let mut caps = vec![
                    Capability::Park,
                    Capability::IdleHold,
                    Capability::CacheRetention,
                    Capability::IdleTimeout,
                    Capability::Images,
                    Capability::Files,
                    Capability::Projects,
                    Capability::WorkGithubRead,
                    Capability::WorkPackageVersionV1,
                    Capability::ResolvePath,
                    Capability::Workspaces,
                    Capability::OperatorWorkspaces,
                    Capability::ForgetSession,
                    Capability::McpServers,
                    Capability::McpSourcePolicy,
                    Capability::McpNativeSources,
                    Capability::CatalogProbe,
                    Capability::CatalogProbeCancel,
                    Capability::DelegationConfig,
                    Capability::OperatorResume,
                    Capability::PromptMailboxSnapshot,
                    Capability::Steering,
                    Capability::PluginContext,
                    Capability::Skills,
                    Capability::HookSets,
                    Capability::UnstableQuota,
                    Capability::WorkspacePrepare,
                    Capability::AgentSwitch,
                    Capability::QuotaRead,
                ];
                if crate::work_isolation::available() {
                    caps.push(Capability::WorkIsolatedLockV1);
                }
                caps
            }),
            mcp_isolation: announce.mcp_isolation,
            runtime_profiles: announce.runtime_profiles,
            workspace_roots: announce.workspace_roots,
            attached_sessions: attached()?,
        },
    )
    .await?;
    let answer = match tokio::time::timeout(read_timeout, stream.next()).await {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str::<CollectorFrame>(&text)
            .map_err(|_| anyhow::anyhow!("invalid collector hello response"))?,
        _ => return Err(crate::transport::failure(crate::transport::Stage::HelloTimeout)),
    };
    Ok((sink, stream, answer))
}

/// Host shutdown (ACP core §2.3): the connection loop is already stopped;
/// dropping every handle closes each actor's command channel, so each takes
/// its graceful path — SIGTERM its adapter's group, SIGKILL after the grace.
/// Returning without waiting would let the runtime drop the actors instead,
/// and `Adapter::drop` SIGKILLs at once. Bounded: an actor still starting
/// does not read its commands and is left to that drop.
async fn shut_down(sessions: &Sessions, bound: Duration) {
    let handles = {
        let mut map = sessions.lock().expect("sessions lock");
        map.closing = true;
        std::mem::take(&mut map.handles)
    };
    let actors: Vec<_> = handles.into_values().map(|handle| handle.finished()).collect();
    if tokio::time::timeout(bound, futures::future::join_all(actors))
        .await
        .is_err()
    {
        tracing::warn!(?bound, "session actors did not stop in time; killing their adapters");
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect_once(
    configured: (&HostConfig, &crate::transport::CollectorTransport),
    uplink: &Uplink,
    sessions: &Sessions,
    probes: &Probes,
    homes: &Arc<Registry>,
    skills: &Arc<SkillSync>,
    replies: &mut mpsc::UnboundedReceiver<HostFrame>,
    backoff: &mut Duration,
) -> Result<()> {
    struct CancelCatalogs(crate::delegation::CatalogProbes);
    impl Drop for CancelCatalogs {
        fn drop(&mut self) {
            self.0.cancel_all();
        }
    }
    let _cancel_catalogs = CancelCatalogs(probes.catalog.clone());
    let _cancel_checks = CancelCatalogs(probes.checks.clone());
    let (cfg, transport) = configured;
    // Nothing of the agents goes to this collector until it asks.
    cfg.roster.new_connection();
    let (mut sink, mut stream, answer) = handshake(
        transport,
        &cfg.host_id,
        &cfg.key,
        Announce {
            workspace_roots: cfg.reported_roots(),
            mcp_isolation: cfg.mcp_isolation(),
            runtime_profiles: cfg.roster.runtime_profiles(),
        },
        || attached_sessions(uplink, sessions),
        cfg.connect_timeout,
        cfg.read_timeout,
    )
    .await?;
    match answer {
        CollectorFrame::HelloAck { committed, .. } => {
            for (session_id, seq) in committed {
                uplink.fast_forward(&session_id, seq)?;
            }
            skills.reset();
        }
        CollectorFrame::HelloError { code, message } => return Err(HelloRejected { code, message }.into()),
        _ => bail!("unexpected collector hello response"),
    }
    // A bare handshake is not proof the collector is actually committing
    // anything: a persistently failing collector (e.g. disk full) can still
    // ack `hello` and then drop every subsequent frame without acking it
    // (ws.rs never acks past a failed ingest). Resetting backoff here would
    // make the host hammer such a collector at `reconnect_min` forever;
    // instead it is reset below, once the first real `ack` lands, or —
    // failing that — once the connection has simply stayed up for
    // `healthy_after` (an idle host has nothing to ack). So a collector that
    // never acks anything now costs at most one reconnect per
    // `healthy_after`, not an ever-growing backoff.
    tracing::info!(collector = %transport.endpoint.origin(), "connected to collector");

    // Resend everything unacked, then tell the collector we are done.
    let mut sent: HashMap<String, u64> = HashMap::new();
    let seen = AuthSeen {
        roster: &cfg.roster,
        sessions,
    };
    send_pending(&mut sink, uplink, &mut sent, &seen).await?;
    send(&mut sink, &HostFrame::ResendComplete).await?;

    let mut ping = tokio::time::interval(cfg.ping_interval);
    ping.tick().await;
    // Tracks the deadline independently of `select!`'s per-iteration futures:
    // rebuilding `timeout(stream.next())` fresh every loop (as the earlier
    // version did) restarts its clock on every unrelated arm (a ping tick, an
    // outbox wakeup, a reply), so the "no frame in read_timeout" branch could
    // never actually fire. `deadline` only moves when a frame arrives.
    let mut deadline = Instant::now() + cfg.read_timeout;
    // An idle host has nothing to ack, so a connection that simply stays up
    // is proof enough too (the ack-based reset below covers busy hosts).
    let healthy = tokio::time::sleep(cfg.healthy_after);
    tokio::pin!(healthy);
    let mut proven = false;
    loop {
        tokio::select! {
            _ = &mut healthy, if !proven => {
                proven = true;
                *backoff = cfg.reconnect_min;
            }
            _ = uplink.changed() => send_pending(&mut sink, uplink, &mut sent, &seen).await?,
            Some(frame) = replies.recv() => send_reply(&mut sink, uplink, &mut sent, &seen, &frame).await?,
            _ = ping.tick() => sink.send(Message::Ping(Default::default())).await?,
            _ = tokio::time::sleep_until(deadline) => bail!("no frame from collector within {:?}", cfg.read_timeout),
            msg = stream.next() => {
                deadline = Instant::now() + cfg.read_timeout;
                match msg {
                    None => bail!("collector closed the connection"),
                    Some(Err(err)) => return Err(err.into()),
                    Some(Ok(Message::Text(text))) => match serde_json::from_str::<CollectorFrame>(&text) {
                        Ok(frame) => {
                            if matches!(frame, CollectorFrame::Ack { .. }) {
                                // Proof the collector is actually committing
                                // frames, not just accepting the handshake:
                                // only now is it safe to forget the backoff
                                // accumulated from earlier failed attempts.
                                *backoff = cfg.reconnect_min;
                            }
                            handle(cfg, uplink, sessions, probes, homes, skills, frame)?
                        }
                        // By the error's kind and place only: its text can
                        // quote a string of the frame, a header value say.
                        Err(err) => tracing::warn!(
                            kind = ?err.classify(),
                            line = err.line(),
                            column = err.column(),
                            "ignoring unknown or invalid frame"
                        ),
                    },
                    Some(Ok(Message::Close(_))) => bail!("collector closed the connection"),
                    Some(Ok(_)) => {} // ping/pong/binary: liveness only
                }
            },
        }
    }
}

/// `hello.attached_sessions`: every session whose actor is still running,
/// with its open turn (ACP core §5.1). Ended actors are pruned here.
fn attached_sessions(uplink: &Uplink, sessions: &Sessions) -> Result<Vec<AttachedSession>> {
    let live: Vec<(String, SessionHandle)> = {
        let mut map = sessions.lock().expect("sessions lock");
        map.handles.retain(|_, handle| !handle.is_ended());
        let SessionMap { handles, agents, .. } = &mut *map;
        agents.retain(|id, _| handles.contains_key(id));
        map.handles.iter().map(|(id, h)| (id.clone(), h.clone())).collect()
    };
    let mut out = Vec::new();
    for (session_id, handle) in live {
        out.push(AttachedSession {
            last_seq: uplink.last_seq(&session_id)?,
            open_turn_id: handle.open_turn_id(),
            ending: Some(handle.is_ending()),
            session_id,
        });
    }
    out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    Ok(out)
}

/// The running actor for `session_id`, if any.
fn live_session(sessions: &Sessions, session_id: &str) -> Option<SessionHandle> {
    sessions
        .lock()
        .expect("sessions lock")
        .handles
        .get(session_id)
        .filter(|h| !h.is_ended())
        .cloned()
}

fn not_attached(uplink: &Uplink, request_id: String) {
    uplink.reply(HostFrame::Error {
        request_id,
        code: "not_attached".into(),
        message: "session is not attached on this host".into(),
    });
}

/// A `start_session` or `resume_session`.
struct AttachRequest {
    generation: Option<u64>,
    roots: Vec<PathBuf>,
    request_id: String,
    session_id: String,
    committed_seq: u64,
    agent: String,
    cwd: String,
    attach: Attach,
    config: SessionConfig,
    mcp: McpDelivery,
    hooks: Option<hennery_proto::frames::HookDelivery>,
}

/// Start or resume a session (ACP core §4.3), idempotently (§2.2).
fn attach(
    cfg: &HostConfig,
    uplink: &Uplink,
    sessions: &Sessions,
    homes: &Arc<Registry>,
    req: AttachRequest,
) -> Result<()> {
    let Some(command) = cfg.roster.command(&req.agent) else {
        // An agent the owner turned off is not unknown: no new session and
        // no resume until it is on again (redesign 2026-12 §9.1).
        let (code, message) = if cfg.roster.is_off(&req.agent) {
            ("agent_off", format!("{} is turned off on this host", req.agent))
        } else {
            (
                "unknown_agent",
                format!("agent {} is not configured on this host", req.agent),
            )
        };
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: code.into(),
            message,
        });
        return Ok(());
    };
    // The adapter starts in exactly the directory whose hat the collector
    // decided (plan 5c decision 5): a cwd that no longer resolves to itself
    // (a symlink swapped in since, or one sent from before hats) is refused.
    if let Some(problem) = cwd_problem(&req.cwd) {
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: "cwd_not_canonical".into(),
            message: problem,
        });
        return Ok(());
    }
    // Servers this host cannot keep the agent to, unless the collector
    // waived that, are refused before anything is spawned: never dropped,
    // never passed (plan 8c, the lane's L3).
    let profile = cfg.profile(&req.agent);
    if let Some(source) = &req.mcp.source_policy
        && (req.mcp.isolation_waived
            || source.request_id != req.request_id
            || source.policy == hennery_proto::mcp_source::McpSourcePolicy::Legacy
            || !profile.supports_source(source.policy))
    {
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: "mcp_source_policy_unsupported".into(),
            message: "this profile cannot honor the requested MCP source policy".into(),
        });
        return Ok(());
    }
    if let Some(problem) =
        crate::profile::mcp_refusal(&req.agent, profile, &req.mcp.mcp_servers, req.mcp.isolation_waived)
    {
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: "mcp_isolation_unavailable".into(),
            message: problem,
        });
        return Ok(());
    }
    // Hook sets for an agent that cannot run them are refused before
    // anything is spawned, never dropped (skills spec §8, fail-closed).
    if req.hooks.is_some() && !profile.supports_hook_sets() {
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: "hook_sets_unsupported".into(),
            message: format!("agent {} cannot run hook sets", req.agent),
        });
        return Ok(());
    }
    // Before anything can be enqueued for this session: continue from the
    // larger of this host's counter and the collector's (ACP core §5.1), so
    // a session resumed after the outbox was lost never reuses a seq.
    uplink.fast_forward(&req.session_id, req.committed_seq)?;
    let mut options = cfg.session_options();
    // Registered before each `session_started` (plan 9d decision 1).
    options.home = Some(HomeRecorder {
        agent: req.agent.clone(),
        registry: homes.clone(),
    });
    spawn_or_restart(uplink, sessions, req, command, profile, options);
    Ok(())
}

/// Why `cwd` cannot be a session's directory here, if it cannot: it must be
/// a directory and in its canonical form (kernel spec §5.2).
fn cwd_problem(cwd: &str) -> Option<String> {
    match crate::paths::resolve(cwd, None) {
        Ok(resolved) if resolved.is_dir && resolved.canonical == cwd => None,
        Ok(resolved) if resolved.is_dir => Some(format!("{cwd:?} resolves to {:?} on this host", resolved.canonical)),
        Ok(_) => Some(format!("{cwd:?} is not a directory on this host")),
        Err(why) => Some(format!("{cwd:?}: {why}")),
    }
}

/// Re-emit `session_started` from a live actor (never a second adapter), or
/// spawn a fresh one. Restart, wait and launch are all decided from one
/// locked read of the map: deciding "is it ending" and "then launch" as two
/// separate locked reads (the old `attach`, separately from this function)
/// let a self-ending actor (task 9: idle reap, adapter exit, a stopped
/// cancel, or a start-failure kill grace) flip `is_ending` in the gap
/// between them, so the first read's "not ending yet" and the second read's
/// "not restartable any more" both looked safe to fall through to a launch —
/// running a second adapter alongside the first while it was still tearing
/// down (fix round 1). This closes that launch gap; `begin_ending` itself
/// still does not take the sessions lock, so it can still land between the
/// check below and `handle.send` — but that only ever answers a `Restart`
/// `not_attached` (retryable), never launches a second adapter.
fn spawn_or_restart(
    uplink: &Uplink,
    sessions: &Sessions,
    req: AttachRequest,
    command: AgentCommand,
    profile: Profile,
    mut options: SessionOptions,
) {
    let mut map = sessions.lock().expect("sessions lock");
    if map.closing {
        // Host shutdown: the collector sees this connection end and
        // reconciles the start after the next handshake (ACP core §5.1).
        tracing::info!(session_id = %req.session_id, "host shutting down; not attaching");
        return;
    }
    // A forget is removing this agent session's data (plan 9d B7): it is
    // not loaded meanwhile. Checked on every re-decide too.
    if let Attach::Load { agent_session_id } = &req.attach
        && map.forgetting.contains_key(agent_session_id)
    {
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: "forgetting".into(),
            message: "the agent's data for this session is being removed".into(),
        });
        return;
    }
    // The old actor is ending — a park or close is queued ahead of this
    // request, or it began ending by itself — and may still be killing its
    // adapter: a `Restart` sent now would be answered `not_attached`, and
    // launching a fresh adapter now would run it alongside the old one.
    // Wait for it to finish, then re-decide from scratch under a fresh lock:
    // by then the entry reads `is_ended` (the common case), or another
    // attach already replaced it (handled the same way, recursively).
    if let Some(old) = map
        .handles
        .get(&req.session_id)
        .filter(|h| h.is_ending() && !h.is_ended())
        .cloned()
    {
        drop(map);
        let (uplink, sessions) = (uplink.clone(), sessions.clone());
        tokio::spawn(async move {
            old.finished().await;
            spawn_or_restart(&uplink, &sessions, req, command, profile, options);
        });
        return;
    }
    if let Some(handle) = map.handles.get(&req.session_id).filter(|h| !h.is_ended())
        && req.generation.is_some()
        && handle.attach_generation() != req.generation
    {
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: "attach_generation_conflict".into(),
            message: "attached generation differs".into(),
        });
        return;
    }
    if let Some(handle) = map.handles.get(&req.session_id).filter(|h| !h.is_ended())
        && handle.mcp_source_policy() != req.mcp.source_policy.as_ref()
    {
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: "mcp_source_policy_conflict".into(),
            message: "the running process retains its original MCP source policy snapshot".into(),
        });
        return;
    }
    if let Some(handle) = map.handles.get(&req.session_id).filter(|h| !h.is_ended())
        && handle.hook_set_hashes() != session::hook_set_hashes(req.hooks.as_ref())
    {
        uplink.reply(HostFrame::Error {
            request_id: req.request_id,
            code: "hook_sets_conflict".into(),
            message: "the running process keeps the hook sets it was started with".into(),
        });
        return;
    }
    if let Some(handle) = map.handles.get(&req.session_id).filter(|h| !h.is_ended())
        && handle.send(SessionCmd::Restart {
            request_id: req.request_id.clone(),
        })
    {
        return;
    }
    // Read at the actual launch under the same lock as hold updates: an
    // attach waiting for an old actor's teardown must take the latest state.
    options.idle_held = map.idle_holds.contains(&req.session_id);
    if let Some(seconds) = map.idle_timeout_secs {
        options.idle_timeout = (seconds != 0).then(|| Duration::from_secs(u64::from(seconds)));
    }
    let launch = Launch {
        request_id: req.request_id,
        session_id: req.session_id.clone(),
        attach: req.attach,
        config: req.config,
        agent: command,
        cwd: PathBuf::from(req.cwd),
        profile,
        mcp_source_policy: req.mcp.source_policy,
        mcp_servers: req.mcp.mcp_servers,
        hooks: req.hooks,
    };
    let handle = match req.generation {
        Some(generation) => session::launch_delegated_in(uplink.clone(), launch, options, generation, req.roots),
        None => session::launch(uplink.clone(), launch, options),
    };
    map.agents.insert(req.session_id.clone(), req.agent);
    map.handles.insert(req.session_id, handle);
}

fn handle(
    cfg: &HostConfig,
    uplink: &Uplink,
    sessions: &Sessions,
    probes: &Probes,
    homes: &Arc<Registry>,
    skills: &Arc<SkillSync>,
    frame: CollectorFrame,
) -> Result<()> {
    match frame {
        CollectorFrame::Workspace { request_id, operation } => {
            if operation["kind"] == "cleanup"
                && sessions
                    .lock()
                    .expect("sessions lock")
                    .handles
                    .values()
                    .any(|h| !h.is_ended() && operation["root"].as_str().is_none_or(|root| h.cwd.starts_with(root)))
            {
                uplink.reply(HostFrame::WorkspaceResult {
                    request_id,
                    result: serde_json::json!({"error":"host has attached sessions; cleanup deferred"}),
                });
                return Ok(());
            }
            let uplink = uplink.clone();
            let roots = cfg.workspace_roots.clone();
            tokio::spawn(async move {
                let result = crate::workspace::operate(operation, &roots).await;
                uplink.reply(HostFrame::WorkspaceResult {
                    request_id,
                    result: match result {
                        Ok(value) => value,
                        Err(err) => serde_json::json!({"error":err.to_string()}),
                    },
                });
            });
        }
        CollectorFrame::SetIdleTimeout { seconds } => {
            let mut map = sessions.lock().expect("sessions lock");
            map.idle_timeout_secs = seconds;
            let timeout = seconds.map_or(cfg.idle_timeout, |s| Duration::from_secs(u64::from(s)));
            for handle in map.handles.values() {
                handle.send(SessionCmd::SetIdleTimeout {
                    timeout: (!timeout.is_zero()).then_some(timeout),
                });
            }
        }
        CollectorFrame::CancelWorkCheck { request_id } => probes.checks.cancel(&request_id),
        CollectorFrame::CancelCatalogProbe { request_id } => probes.catalog.cancel(&request_id),
        CollectorFrame::SetIdleHold { session_id, held } => {
            let mut map = sessions.lock().expect("sessions lock");
            if held {
                map.idle_holds.insert(session_id.clone());
            } else {
                map.idle_holds.remove(&session_id);
            }
            if let Some(handle) = map.handles.get(&session_id) {
                // A hold is state, not a request. Retaining it above is
                // sufficient if this actor is ending or already detached.
                handle.send(SessionCmd::SetIdleHold { held });
            }
        }
        CollectorFrame::ProbeCatalog {
            request_id,
            agent,
            cwd,
            operator_initiated,
        } => {
            let Ok(lease) = probes.catalog.begin(&request_id) else {
                uplink.reply(HostFrame::Error {
                    request_id,
                    code: "busy".into(),
                    message: "catalog probe busy".into(),
                });
                return Ok(());
            };
            let Some(command) = cfg.roster.command(&agent) else {
                uplink.reply(HostFrame::Error {
                    request_id,
                    code: "unknown_agent".into(),
                    message: "runtime unavailable".into(),
                });
                return Ok(());
            };
            let (catalogs, profile, roots, uplink, roster) = (
                probes.catalog.clone(),
                cfg.profile(&agent),
                cfg.workspace_roots.clone(),
                uplink.clone(),
                cfg.roster.clone(),
            );
            tokio::spawn(async move {
                let result = tokio::select! {
                    biased;
                    _ = lease.token.cancelled() => return,
                    result = async { if operator_initiated {
                    catalogs
                        .operator_catalog(&agent, command, profile, PathBuf::from(cwd))
                        .await
                } else {
                    catalogs
                        .catalog(&agent, command, profile, PathBuf::from(cwd), roots)
                        .await
                } } => result,
                };
                // What the probe said of the agent's sign-in (redesign
                // 2026-12 §9.1, "Check again").
                match &result {
                    Ok(_) => roster.auth_seen(&agent, hennery_proto::frames::AgentAuth::Ok),
                    Err(error) if error.to_string() == "auth_required" => {
                        roster.auth_seen(&agent, hennery_proto::frames::AgentAuth::Missing)
                    }
                    Err(_) => {}
                }
                uplink.reply(match result {
                    Ok(catalog) => HostFrame::Catalog { request_id, catalog },
                    Err(error) => HostFrame::Error {
                        request_id,
                        code: match error.to_string().as_str() {
                            "cwd_unavailable" => "cwd_unavailable",
                            "busy" => "busy",
                            "timeout" => "timeout",
                            "auth_required" => "auth_required",
                            _ => "adapter_failed",
                        }
                        .into(),
                        message: if error.to_string() == "auth_required" {
                            "runtime is not signed in (Authentication required)"
                        } else {
                            "runtime catalog unavailable"
                        }
                        .into(),
                    },
                });
                drop(lease);
            });
        }
        CollectorFrame::DelegatedAttach {
            operator_initiated,
            request_id,
            session_id,
            committed_seq,
            agent,
            cwd,
            config,
            hat_id: _,
            mcp,
            hooks,
            attach_generation,
            agent_session_id,
        } => attach(
            cfg,
            uplink,
            sessions,
            homes,
            AttachRequest {
                generation: Some(attach_generation),
                // The collector has already authorized this existing operator
                // session. Still require its exact canonical cwd at launch.
                roots: if operator_initiated {
                    vec![PathBuf::from(&cwd)]
                } else {
                    cfg.workspace_roots.clone()
                },
                request_id,
                session_id,
                committed_seq,
                agent,
                cwd,
                config,
                mcp,
                hooks,
                attach: match agent_session_id {
                    Some(agent_session_id) => Attach::Load { agent_session_id },
                    None => Attach::New,
                },
            },
        )?,
        CollectorFrame::DelegatedPrompt {
            request_id,
            session_id,
            turn_id,
            content,
            expected,
            plugin_context,
        } => match live_session(sessions, &session_id) {
            Some(handle)
                if handle.send(SessionCmd::FencedPrompt {
                    request_id: request_id.clone(),
                    turn_id,
                    content,
                    expected,
                    plugin_context,
                }) => {}
            _ => not_attached(uplink, request_id),
        },
        CollectorFrame::StartSession {
            request_id,
            session_id,
            committed_seq,
            agent,
            cwd,
            config,
            // Carried for plan 8h's composed `CODEX_HOME`; unused here.
            hat_id: _,
            mcp,
            hooks,
        } => attach(
            cfg,
            uplink,
            sessions,
            homes,
            AttachRequest {
                generation: None,
                roots: cfg.workspace_roots.clone(),
                request_id,
                session_id,
                committed_seq,
                agent,
                cwd,
                attach: Attach::New,
                config,
                mcp,
                hooks,
            },
        )?,
        CollectorFrame::ResumeSession {
            request_id,
            session_id,
            committed_seq,
            agent,
            cwd,
            agent_session_id,
            config,
            hat_id: _,
            mcp,
            hooks,
        } => attach(
            cfg,
            uplink,
            sessions,
            homes,
            AttachRequest {
                generation: None,
                roots: cfg.workspace_roots.clone(),
                request_id,
                session_id,
                committed_seq,
                agent,
                cwd,
                attach: Attach::Load { agent_session_id },
                config,
                mcp,
                hooks,
            },
        )?,
        CollectorFrame::Steer {
            request_id,
            session_id,
            turn_id,
            content,
        } => match live_session(sessions, &session_id) {
            Some(handle)
                if handle.send(SessionCmd::Steer {
                    request_id: request_id.clone(),
                    turn_id,
                    content,
                }) => {}
            _ => not_attached(uplink, request_id),
        },
        CollectorFrame::Prompt {
            request_id,
            session_id,
            turn_id,
            content,
            plugin_context,
        } => match live_session(sessions, &session_id) {
            Some(handle)
                if handle.send(SessionCmd::Prompt {
                    request_id: request_id.clone(),
                    turn_id,
                    content,
                    plugin_context,
                }) => {}
            _ => not_attached(uplink, request_id),
        },
        CollectorFrame::ParkSession { request_id, session_id } => match live_session(sessions, &session_id) {
            Some(handle)
                if handle.send(SessionCmd::Park {
                    request_id: request_id.clone(),
                }) => {}
            _ => not_attached(uplink, request_id),
        },
        CollectorFrame::CloseSession { request_id, session_id } => match live_session(sessions, &session_id) {
            Some(handle)
                if handle.send(SessionCmd::Close {
                    request_id: request_id.clone(),
                }) => {}
            _ => not_attached(uplink, request_id),
        },
        CollectorFrame::CancelTurn {
            request_id,
            session_id,
            turn_id,
        } => match live_session(sessions, &session_id) {
            Some(handle)
                if handle.send(SessionCmd::Cancel {
                    request_id: request_id.clone(),
                    turn_id,
                }) => {}
            _ => not_attached(uplink, request_id),
        },
        CollectorFrame::SetConfig {
            request_id,
            session_id,
            config_id,
            value,
        } => match live_session(sessions, &session_id) {
            Some(handle)
                if handle.send(SessionCmd::SetConfig {
                    request_id: request_id.clone(),
                    config_id,
                    value,
                }) => {}
            _ => not_attached(uplink, request_id),
        },
        CollectorFrame::AnswerPermission {
            request_id,
            session_id,
            pending_id,
            option_id,
        } => answer(
            uplink,
            sessions,
            request_id,
            &session_id,
            pending_id,
            Answer::Permission { option_id },
        ),
        CollectorFrame::AnswerElicitation {
            request_id,
            session_id,
            pending_id,
            action,
            content,
        } => answer(
            uplink,
            sessions,
            request_id,
            &session_id,
            pending_id,
            Answer::Elicitation { action, content },
        ),
        CollectorFrame::Ack { session_id, ack_seq } => uplink.ack(&session_id, ack_seq)?,
        // Probes (ACP core §3.3, §7), answered from blocking threads.
        CollectorFrame::WorkGithubRead {
            request_id,
            read,
            variables,
        } => probes.work_github(uplink, request_id, read, variables),
        CollectorFrame::ListProjects { request_id } => {
            probes.list(uplink, request_id, cfg.workspace_roots.clone(), cfg.home.clone())
        }
        CollectorFrame::BrowseDirectory { request_id, path } => {
            probes.browse(uplink, request_id, path, cfg.workspace_roots.clone(), cfg.home.clone())
        }
        CollectorFrame::ReadFile { request_id, cwd, path } => probes.file(uplink, request_id, cwd, path),
        CollectorFrame::ForgetFiles { request_id, session_id } => {
            if live_session(sessions, &session_id).is_some() {
                uplink.reply(HostFrame::Error {
                    request_id,
                    code: "busy".into(),
                    message: "The session is still attached; retry cleanup after it closes.".into(),
                });
            } else {
                probes.forget_files(uplink, request_id, cfg.data_dir.join("session-files"), session_id);
            }
        }
        CollectorFrame::ResolvePath { request_id, path } => probes.resolve(uplink, request_id, path, cfg.home.clone()),
        // A purged hat (plan 9c decision 12): nothing of it is kept here
        // yet. Plan 8 deletes the hat's composed agent home here, after
        // checking that the id is `hat-<hex>` before building a path from
        // it (A7).
        // A purged hat (kernel spec §5.5). Plan 8 deletes the hat's
        // composed agent home here, and is bound by plan 9c's review: only
        // for an id that is `hat-<hex>`, never building a path from
        // anything else, and only once no adapter of that hat runs; until
        // then, deferred. Idempotent: it comes after every handshake.
        CollectorFrame::ForgetHat { hat_id } => tracing::info!(%hat_id, "the collector purged a hat"),
        // The owner's switches (redesign 2026-12 §9.1): a collector that
        // asks hears of every change on this connection from now on.
        CollectorFrame::ListAgents { request_id } => {
            cfg.roster.asked();
            uplink.reply(cfg.roster.frame(Some(request_id)));
        }
        CollectorFrame::SetAgent {
            request_id,
            agent,
            enabled,
        } => {
            cfg.roster.asked();
            match cfg.roster.switch(&agent, enabled) {
                Ok(()) => uplink.reply(cfg.roster.frame(Some(request_id))),
                Err(refused) => uplink.reply(HostFrame::Error {
                    request_id,
                    code: refused.code.into(),
                    message: refused.message,
                }),
            }
        }
        // An agent's account and limits, read now with no session (usage
        // on demand): only an agent the roster launches, with the same
        // program and home every hat gets, so the reading is every hat's.
        CollectorFrame::ReadQuota { request_id, agent } => {
            let Some(command) = cfg.roster.command(&agent) else {
                uplink.reply(HostFrame::Error {
                    request_id,
                    code: "unknown_agent".into(),
                    message: "the agent is off or not installed on this host".into(),
                });
                return Ok(());
            };
            let (reads, profile, uplink) = (probes.quota.clone(), cfg.profile(&agent), uplink.clone());
            let cwd = cfg.home.clone().unwrap_or_else(|| cfg.data_dir.clone());
            tokio::spawn(async move {
                match reads.read(&agent, command, profile, cwd).await {
                    Ok(report) => uplink.reply(HostFrame::QuotaRead {
                        request_id,
                        agent,
                        report,
                    }),
                    Err(code) => uplink.reply(HostFrame::Error {
                        request_id,
                        code: code.into(),
                        message: match code {
                            "busy" => "the host is reading limits already",
                            "timeout" => "the adapter did not answer in time",
                            "quota_unsupported" => "the adapter reports no limits",
                            "empty" => "the adapter reported no account and no limit",
                            _ => "the adapter failed",
                        }
                        .into(),
                    }),
                }
            });
        }
        CollectorFrame::ForgetSession {
            request_id,
            agent,
            agent_session_id,
            agent_home,
            fallback,
        } => forget(
            cfg,
            uplink,
            sessions,
            homes,
            request_id,
            Forget {
                agent,
                agent_session_id,
                agent_home,
                fallback,
            },
        ),
        // Blocking work (extraction, symlinks, sqlite): off the read loop.
        // The generation is read here, in frame order, so a thread that
        // runs after a reconnect cannot act for the old connection.
        CollectorFrame::SkillSync { revision, items } => {
            let (skills, uplink, generation) = (skills.clone(), uplink.clone(), skills.generation());
            std::thread::spawn(move || skills.on_sync(&uplink, generation, revision, items));
        }
        CollectorFrame::SkillArchive { id, content_hash, data } => {
            let (skills, uplink, generation) = (skills.clone(), uplink.clone(), skills.generation());
            std::thread::spawn(move || skills.on_archive(&uplink, generation, &id, &content_hash, &data));
        }
        CollectorFrame::HelloAck { .. } | CollectorFrame::HelloError { .. } => {}
    }
    Ok(())
}

/// `forget_session` (plan 9d decision 8): the id first, then the registry
/// (B1), then, under the sessions lock, that no live actor has the agent's
/// session (decision 13, B7: an actor still ending counts, it may still
/// write). Then the forget runs in a task of its own, its marker refusing
/// any attach of that agent session until it is done, and answers on this
/// connection's reply channel.
fn forget(
    cfg: &HostConfig,
    uplink: &Uplink,
    sessions: &Sessions,
    homes: &Arc<Registry>,
    request_id: String,
    f: Forget,
) {
    if !crate::forget::valid_id(&f.agent_session_id) {
        uplink.reply(HostFrame::Error {
            request_id,
            code: "invalid".into(),
            message: "not an agent session id".into(),
        });
        return;
    }
    match homes.contains(&f.agent, &f.agent_session_id, &f.agent_home) {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(agent = %f.agent, "a forget for an agent home this host never registered; refused");
            return uplink.reply(crate::forget::refused(request_id, ForgetReason::UnknownToHost, false));
        }
        Err(err) => {
            tracing::error!(error = %err, "reading the agent-home registry failed");
            return uplink.reply(crate::forget::refused(request_id, ForgetReason::IoError, true));
        }
    }
    {
        let mut map = sessions.lock().expect("sessions lock");
        let attached = map
            .handles
            .values()
            .any(|h| !h.is_ended() && h.agent_session_id().as_deref() == Some(f.agent_session_id.as_str()));
        if attached {
            return uplink.reply(crate::forget::refused(request_id, ForgetReason::Attached, true));
        }
        // One forget per agent session at a time (the review's item 3).
        if map.forgetting.contains_key(&f.agent_session_id) {
            return uplink.reply(crate::forget::refused(request_id, ForgetReason::InProgress, true));
        }
        *map.forgetting.entry(f.agent_session_id.clone()).or_default() += 1;
    }
    let ctx = ForgetContext {
        agents: cfg.roster.commands(),
        data_dir: cfg.data_dir.clone(),
        home: cfg.home.clone(),
        hooks: crate::walk::Hooks::default(),
        // Looked up in the forget's blocking task, not here.
        account: None,
        codex_app_server: cfg.roster.codex_app_server(),
        codex_pin: crate::runtime::manifest::Manifest::embedded().codex_app_server,
        deadline: crate::forget::FORGET_DEADLINE,
    };
    let (uplink, sessions) = (uplink.clone(), sessions.clone());
    tokio::spawn(async move {
        let done = crate::forget::forget(&ctx, &f).await;
        {
            let mut map = sessions.lock().expect("sessions lock");
            if let Some(n) = map.forgetting.get_mut(&f.agent_session_id) {
                *n -= 1;
                if *n == 0 {
                    map.forgetting.remove(&f.agent_session_id);
                }
            }
        }
        uplink.reply(done.into_frame(request_id));
    });
}

/// An operator's answer goes to the session's live actor, which reports
/// `answer_result`. With no live actor there is no question to answer: the
/// rejection is correlated, like a prompt's, and the collector records the
/// answer as not delivered.
fn answer(
    uplink: &Uplink,
    sessions: &Sessions,
    request_id: String,
    session_id: &str,
    pending_id: String,
    answer: Answer,
) {
    match live_session(sessions, session_id) {
        Some(handle)
            if handle.send(SessionCmd::Answer {
                request_id: request_id.clone(),
                pending_id,
                answer,
            }) => {}
        _ => not_attached(uplink, request_id),
    }
}

async fn send_pending<S>(
    sink: &mut S,
    uplink: &Uplink,
    sent: &mut HashMap<String, u64>,
    seen: &AuthSeen<'_>,
) -> Result<()>
where
    S: futures::Sink<Message> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    for frame in uplink.pending()? {
        if let HostFrame::Session { session_id, seq, body } = &frame {
            if sent.get(session_id).is_some_and(|last| seq <= last) {
                continue;
            }
            sent.insert(session_id.clone(), *seq);
            seen.observe(session_id, body);
        }
        send(sink, &frame).await?;
    }
    Ok(())
}

/// What a session says of its agent's sign-in (redesign 2026-12 §9.1): a
/// start refused as `agent_not_logged_in`, or a turn ended for
/// `auth_required` (an expired login shows at the first prompt, not at a
/// resume), means not signed in; a turn that completed means signed in. A
/// start alone proves nothing. Read as the facts go out, so a resent fact
/// says it again, harmlessly.
struct AuthSeen<'a> {
    roster: &'a crate::roster::Roster,
    sessions: &'a Sessions,
}

impl AuthSeen<'_> {
    fn observe(&self, session_id: &str, body: &hennery_proto::frames::SessionBody) {
        use hennery_proto::frames::{AgentAuth, SessionBody, TurnOutcome};
        let auth = match body {
            SessionBody::StartFailed { code, .. } if code == "agent_not_logged_in" => AgentAuth::Missing,
            SessionBody::TurnEnded {
                outcome: TurnOutcome::Failed,
                stop_reason,
                ..
            } if stop_reason.as_deref() == Some("auth_required") => AgentAuth::Missing,
            SessionBody::TurnEnded {
                outcome: TurnOutcome::Completed,
                ..
            } => AgentAuth::Ok,
            _ => return,
        };
        let agent = self
            .sessions
            .lock()
            .expect("sessions lock")
            .agents
            .get(session_id)
            .cloned();
        if let Some(agent) = agent {
            self.roster.auth_seen(&agent, auth);
        }
    }
}

/// A reply, after every fact already in the outbox: the `select!` above is
/// unbiased, so without this a `not_attached` rejection could overtake the
/// `session_parked`/`session_closed` its actor emitted just before it.
async fn send_reply<S>(
    sink: &mut S,
    uplink: &Uplink,
    sent: &mut HashMap<String, u64>,
    seen: &AuthSeen<'_>,
    frame: &HostFrame,
) -> Result<()>
where
    S: futures::Sink<Message> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    send_pending(sink, uplink, sent, seen).await?;
    send(sink, frame).await
}

async fn send<S>(sink: &mut S, frame: &HostFrame) -> Result<()>
where
    S: futures::Sink<Message> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    sink.send(Message::text(serde_json::to_string(frame)?)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hennery_proto::frames::{ParkReason, SessionBody};

    #[tokio::test]
    async fn a_live_actor_cannot_acknowledge_a_different_source_snapshot() {
        use hennery_proto::mcp_source::{McpSourcePolicy, McpSourceSnapshot};
        for initial in [
            None,
            Some(McpSourceSnapshot {
                policy: McpSourcePolicy::ManagedOnly,
                revision: 1,
                request_id: "original".into(),
            }),
        ] {
            let (uplink, mut replies) = Uplink::new(Outbox::open_in_memory().unwrap());
            let command = AgentCommand::parse("unused-source-policy-test-adapter").unwrap();
            // No await before the assertion: the actor cannot spawn a process.
            let handle = session::launch(
                uplink.clone(),
                Launch {
                    mcp_source_policy: initial.clone(),
                    request_id: "original".into(),
                    session_id: "s1".into(),
                    attach: Attach::New,
                    config: SessionConfig::default(),
                    agent: command.clone(),
                    cwd: "/tmp".into(),
                    profile: Profile::Claude,
                    mcp_servers: vec![],
                    hooks: None,
                },
                SessionOptions::default(),
            );
            let sessions = Arc::new(Mutex::new(SessionMap::default()));
            sessions.lock().unwrap().handles.insert("s1".into(), handle.clone());
            spawn_or_restart(
                &uplink,
                &sessions,
                AttachRequest {
                    generation: None,
                    roots: vec![],
                    request_id: "later".into(),
                    session_id: "s1".into(),
                    committed_seq: 0,
                    agent: "claude".into(),
                    cwd: "/tmp".into(),
                    attach: Attach::Load {
                        agent_session_id: "saved".into(),
                    },
                    config: SessionConfig::default(),
                    mcp: McpDelivery {
                        source_policy: Some(McpSourceSnapshot {
                            policy: McpSourcePolicy::ManagedPlusNative,
                            revision: 2,
                            request_id: "later".into(),
                        }),
                        ..Default::default()
                    },
                    hooks: None,
                },
                command,
                Profile::Claude,
                SessionOptions::default(),
            );
            assert!(
                matches!(replies.try_recv().unwrap(), HostFrame::Error { code, request_id, .. }
                if code == "mcp_source_policy_conflict" && request_id == "later")
            );
            assert_eq!(handle.mcp_source_policy(), initial.as_ref());
        }
    }

    #[tokio::test]
    async fn a_live_actor_keeps_the_hook_sets_it_was_started_with() {
        use hennery_proto::frames::{HookDelivery, HookSetDelivery};
        let delivery = |hash: &str| HookDelivery {
            sets: vec![HookSetDelivery {
                id: "hs-1".into(),
                name: "guard".into(),
                content_hash: hash.into(),
                hooks: Default::default(),
            }],
        };
        for (initial, later) in [
            (None, Some(delivery("sha256:a"))),
            (Some(delivery("sha256:a")), None),
            (Some(delivery("sha256:a")), Some(delivery("sha256:b"))),
        ] {
            let (uplink, mut replies) = Uplink::new(Outbox::open_in_memory().unwrap());
            let command = AgentCommand::parse("unused-hook-sets-test-adapter").unwrap();
            // No await before the assertion: the actor cannot spawn a process.
            let handle = session::launch(
                uplink.clone(),
                Launch {
                    mcp_source_policy: None,
                    request_id: "original".into(),
                    session_id: "s1".into(),
                    attach: Attach::New,
                    config: SessionConfig::default(),
                    agent: command.clone(),
                    cwd: "/tmp".into(),
                    profile: Profile::Claude,
                    mcp_servers: vec![],
                    hooks: initial.clone(),
                },
                SessionOptions::default(),
            );
            let sessions = Arc::new(Mutex::new(SessionMap::default()));
            sessions.lock().unwrap().handles.insert("s1".into(), handle.clone());
            spawn_or_restart(
                &uplink,
                &sessions,
                AttachRequest {
                    generation: None,
                    roots: vec![],
                    request_id: "later".into(),
                    session_id: "s1".into(),
                    committed_seq: 0,
                    agent: "claude".into(),
                    cwd: "/tmp".into(),
                    attach: Attach::Load {
                        agent_session_id: "saved".into(),
                    },
                    config: SessionConfig::default(),
                    mcp: McpDelivery::default(),
                    hooks: later,
                },
                command,
                Profile::Claude,
                SessionOptions::default(),
            );
            assert!(
                matches!(replies.try_recv().unwrap(), HostFrame::Error { code, request_id, .. }
                if code == "hook_sets_conflict" && request_id == "later")
            );
            assert_eq!(handle.hook_set_hashes(), session::hook_set_hashes(initial.as_ref()));
        }
    }

    #[tokio::test]
    async fn attached_snapshots_report_a_park_queued_before_the_actor_reads_it() {
        let (uplink, _replies) = Uplink::new(Outbox::open_in_memory().unwrap());
        // No await: the actor cannot poll or spawn an adapter before this snapshot.
        let handle = session::start(
            uplink.clone(),
            "start".into(),
            "s1".into(),
            AgentCommand::parse("unused-snapshot-test-adapter").unwrap(),
            "/tmp".into(),
        );
        let sessions = Arc::new(Mutex::new(SessionMap::default()));
        sessions.lock().unwrap().handles.insert("s1".into(), handle.clone());
        let snapshot = serde_json::to_value(attached_sessions(&uplink, &sessions).unwrap()).unwrap();
        assert_eq!(snapshot[0]["ending"], false);
        assert!(handle.send(SessionCmd::Park {
            request_id: "park".into()
        }));
        let snapshot = serde_json::to_value(attached_sessions(&uplink, &sessions).unwrap()).unwrap();
        assert_eq!(snapshot[0]["ending"], true);
    }

    #[tokio::test]
    async fn a_reply_goes_out_after_the_facts_already_in_the_outbox() {
        let (uplink, _replies) = Uplink::new(Outbox::open_in_memory().unwrap());
        uplink
            .emit(
                "s1",
                SessionBody::SessionParked {
                    reason: ParkReason::Operator,
                },
            )
            .unwrap();
        let reply = HostFrame::Error {
            request_id: "r1".into(),
            code: "not_attached".into(),
            message: "the session has ended on this host".into(),
        };
        let (mut sink, mut wire) = futures::channel::mpsc::unbounded::<Message>();
        let mut sent = HashMap::new();
        let roster = crate::roster::Roster::default();
        let sessions: Sessions = Arc::default();
        let seen = AuthSeen {
            roster: &roster,
            sessions: &sessions,
        };
        send_reply(&mut sink, &uplink, &mut sent, &seen, &reply).await.unwrap();
        // A fact already on the wire is not sent twice.
        send_reply(&mut sink, &uplink, &mut sent, &seen, &reply).await.unwrap();
        drop(sink);
        let mut kinds = Vec::new();
        while let Some(Message::Text(text)) = wire.next().await {
            let frame: HostFrame = serde_json::from_str(&text).unwrap();
            kinds.push(match frame {
                HostFrame::Session { seq, .. } => format!("session#{seq}"),
                HostFrame::Error { code, .. } => code,
                other => format!("{other:?}"),
            });
        }
        assert_eq!(kinds, ["session#1", "not_attached", "not_attached"]);
    }
}

#[cfg(test)]
mod reconnect_tests {
    use super::*;
    #[test]
    fn jitter_has_floor_half_ceiling_and_retry_after_bounds() {
        let floor = Duration::from_millis(500);
        assert_eq!(reconnect_delay(floor, floor, 0, None), floor);
        assert_eq!(
            reconnect_delay(Duration::from_secs(30), floor, 0, None),
            Duration::from_secs(15)
        );
        assert_eq!(
            reconnect_delay(Duration::from_secs(30), floor, 15_000, None),
            Duration::from_secs(30)
        );
        assert_eq!(
            reconnect_delay(Duration::from_secs(30), floor, 0, Some(1)),
            Duration::from_secs(15)
        );
        assert_eq!(
            reconnect_delay(Duration::from_secs(30), floor, 0, Some(999)),
            Duration::from_secs(300)
        );
    }
}

/// Deterministic seam: production supplies a uniformly sampled offset.
pub fn reconnect_delay(ceiling: Duration, floor: Duration, sample: u64, retry_after: Option<u64>) -> Duration {
    let upper = ceiling.as_millis().min(u64::MAX as u128) as u64;
    let lower = (upper / 2)
        .max(floor.as_millis().min(u64::MAX as u128) as u64)
        .min(upper);
    let span = upper.saturating_sub(lower).saturating_add(1);
    let jitter = Duration::from_millis(lower + sample % span);
    jitter.max(Duration::from_secs(retry_after.unwrap_or(0).min(300)))
}
fn jitter_sample(ceiling: Duration, floor: Duration) -> u64 {
    let upper = ceiling.as_millis().min(u64::MAX as u128) as u64;
    let lower = (upper / 2)
        .max(floor.as_millis().min(u64::MAX as u128) as u64)
        .min(upper);
    let span = upper.saturating_sub(lower).saturating_add(1);
    let limit = u64::MAX - (u64::MAX % span);
    loop {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).expect("OS randomness");
        let sample = u64::from_le_bytes(bytes);
        if sample < limit {
            return sample;
        }
    }
}
