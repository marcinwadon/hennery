//! Usage on demand (plan 2026-12-25), collector side: a real collector (in
//! process), a real host (in process) and the fake adapter as a child
//! process. The collector reads an agent's limits after the host connects
//! and on `POST /api/usage/accounts/refresh`, without any session the
//! operator can see; two requests at once join one read; a host without
//! the capability gets no frame; a host gone mid-read, a crashing adapter,
//! an adapter without limits and an empty answer leave the last reading
//! in place.

use futures::{SinkExt, StreamExt};
use hennery_host::identity::HostKey;
use hennery_host::{AgentCommand, HostConfig};
use hennery_kernel::hosts::{Enrollment, Hosts};
use hennery_kernel::operator::Operator;
use hennery_proto::frames::{
    AgentAuth, AgentReport, AgentState, Capabilities, Capability, CollectorFrame, HostFrame, McpIsolation,
};
use hennery_proto::rest::{HostItem, SessionPage};
use hennery_proto::usage::{QuotaReadOutcome, UsageAccounts};
use hennery_proto::{HELLO_NONCE_HEADER, PROTOCOL_VERSION};
use hennery_sessions::quota_reads::QuotaReads;
use hennery_sessions::{AppState, store::Store};
use hennery_testkit::{FakeScript, SCRIPT_ENV};
use serde_json::json;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const HOST: &str = "host-1";

fn host_key() -> HostKey {
    HostKey::from_seed([1; 32])
}

fn pair_host(hosts: &Hosts) {
    let enrollment = Enrollment {
        public_key: host_key().public_key_hex(),
        name: "test".into(),
        host_version: "test".into(),
        platform: "test".into(),
    };
    hosts.register(HOST, &enrollment, 0).unwrap();
}

struct Collector {
    addr: SocketAddr,
    state: AppState,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Collector {
    /// A collector whose reads keep the default minimum interval.
    async fn start(db: &Path) -> Self {
        Self::start_with(db, QuotaReads::default()).await
    }

    /// A collector that reads again whenever asked.
    async fn start_eager(db: &Path) -> Self {
        Self::start_with(db, QuotaReads::new(Duration::ZERO, Duration::from_secs(10))).await
    }

    async fn start_with(db: &Path, reads: QuotaReads) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind collector");
        let addr = listener.local_addr().unwrap();
        let hosts = Hosts::open(db).unwrap();
        pair_host(&hosts);
        let mut state = AppState::new(Store::open(db).unwrap(), hosts, Operator::open(db).unwrap());
        state.quota_reads = std::sync::Arc::new(reads);
        let task = tokio::spawn(hennery_sessions::serve(listener, state.clone()));
        Self { addr, state, task }
    }

    async fn stop(self) {
        self.state.shutdown.cancel();
        self.task.await.unwrap().unwrap();
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

fn fake(script: &FakeScript) -> AgentCommand {
    let mut command = AgentCommand::parse(env!("CARGO_BIN_EXE_hennery-fake-acp")).unwrap();
    command
        .env
        .push((SCRIPT_ENV.into(), serde_json::to_string(script).unwrap()));
    command
}

/// A host whose agents are `agents`, each the fake adapter with its
/// script. Aborting the task is a host restart.
fn start_host(collector: SocketAddr, data_dir: &Path, agents: &[(&str, &FakeScript)]) -> tokio::task::JoinHandle<()> {
    start_host_with(
        collector,
        data_dir,
        agents
            .iter()
            .map(|(name, script)| (name.to_string(), fake(script)))
            .collect(),
    )
}

/// `start_host` with the agents' commands given.
fn start_host_with(
    collector: SocketAddr,
    data_dir: &Path,
    agents: Vec<(String, AgentCommand)>,
) -> tokio::task::JoinHandle<()> {
    let mut cfg = HostConfig::new(
        format!("ws://{collector}/api/hosts/ws"),
        HOST,
        host_key(),
        data_dir.to_path_buf(),
    );
    cfg.reconnect_min = Duration::from_millis(100);
    cfg.reconnect_max = Duration::from_millis(500);
    cfg.roster = hennery_host::roster::Roster::fixed(agents.into_iter().collect(), Default::default(), None);
    tokio::spawn(async move {
        hennery_host::run(cfg).await.unwrap();
    })
}

fn client(collector: &Collector) -> reqwest::Client {
    hennery_testkit::operator_client(&collector.state.operator)
}

async fn wait_for<T, F, Fut>(what: &str, mut probe: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = probe().await {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_host_connected(c: &reqwest::Client, collector: &Collector) {
    let url = collector.url("/api/hosts");
    wait_for("host connection", || async {
        let hosts: Vec<HostItem> = c.get(&url).send().await.ok()?.json().await.ok()?;
        hosts.iter().any(|h| h.host_id == HOST && h.connected).then_some(())
    })
    .await;
}

async fn wait_host_gone(c: &reqwest::Client, collector: &Collector) {
    let url = collector.url("/api/hosts");
    wait_for("host disconnection", || async {
        let hosts: Vec<HostItem> = c.get(&url).send().await.ok()?.json().await.ok()?;
        hosts.iter().all(|h| h.host_id != HOST || !h.connected).then_some(())
    })
    .await;
}

/// Wait until the host has told the collector of `agents` agents: the
/// connect-time reads are only chosen once that report is in.
async fn wait_agents_known(collector: &Collector, agents: usize) {
    wait_for("the host's agents", || async {
        let report = collector.state.store.host_agents(HOST).ok().flatten()?;
        (report.agents.len() == agents).then_some(())
    })
    .await;
}

async fn usage(c: &reqwest::Client, collector: &Collector) -> UsageAccounts {
    c.get(collector.url("/api/usage/accounts"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// The first card, once there is one.
async fn wait_for_card(c: &reqwest::Client, collector: &Collector) -> UsageAccounts {
    wait_for("a card", || async {
        let usage = usage(c, collector).await;
        (!usage.accounts.is_empty()).then_some(usage)
    })
    .await
}

async fn refresh(c: &reqwest::Client, collector: &Collector, body: serde_json::Value) -> UsageAccounts {
    let resp = c
        .post(collector.url("/api/usage/accounts/refresh"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    resp.json().await.unwrap()
}

async fn sessions(c: &reqwest::Client, collector: &Collector) -> Vec<String> {
    let page: SessionPage = c
        .get(collector.url("/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    page.sessions.into_iter().map(|s| s.session_id).collect()
}

/// The methods the fake logged, in order.
fn logged(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|line| line["method"].as_str().map(str::to_string))
        .collect()
}

fn pools(percent: f64) -> serde_json::Value {
    json!({"pools":[{"poolId":"plan","label":"Plan usage","meters":[
        {"meterId":"five_hour","label":"5-hour limit","usedPercent":percent,"window":"PT5H","resetsAt":"2026-12-25T17:55:00Z"}
    ]}]})
}

fn signed_in() -> serde_json::Value {
    json!({"state":"authenticated","accounts":[
        {"label":"Claude Max","email":"me@example.com","active":true,"_meta":{"claudeCode":{"kind":"claude_ai","plan":"max"}}}
    ]})
}

/// An adapter that reports its account and limits before any session.
fn reporting(percent: f64, log: &Path) -> FakeScript {
    FakeScript {
        quota_status: Some(pools(percent)),
        auth_status: Some(signed_in()),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

fn read_of<'a>(usage: &'a UsageAccounts, agent: &str) -> &'a hennery_proto::usage::QuotaRead {
    usage
        .reads
        .iter()
        .find(|r| r.agent == agent && r.host_id == HOST)
        .unwrap_or_else(|| panic!("no read of {agent} in {:?}", usage.reads))
}

/// After the host connects, the collector reads the limits with no session
/// of the operator's: the card and the hat's row appear with no session
/// behind them, the session list stays empty, and `GET` carries no
/// `reads`.
#[tokio::test]
async fn a_connected_host_is_read_without_any_session() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let host = start_host(
        collector.addr,
        &dir.path().join("host"),
        &[("fake", &reporting(62.0, &log))],
    );
    wait_host_connected(&c, &collector).await;
    let usage = wait_for_card(&c, &collector).await;
    assert_eq!(usage.accounts.len(), 1);
    let account = &usage.accounts[0];
    assert_eq!(account.id, "fake:me@example.com");
    assert_eq!(account.pools[0].meters[0].used_percent, Some(62.0));
    assert_eq!(account.hats.len(), 1, "the host's reading stands for the default hat");
    assert_eq!(account.hats[0].host_ids, [HOST]);
    assert_eq!(usage.hats.len(), 1);
    assert_eq!(usage.hats[0].session_id, None);
    assert_eq!(usage.hats[0].account_id.as_deref(), Some("fake:me@example.com"));
    assert!(usage.reads.is_empty(), "GET carries no reads");
    assert!(
        sessions(&c, &collector).await.is_empty(),
        "no session the operator can see"
    );
    let methods = logged(&log);
    assert!(methods.contains(&"quota/status".to_string()), "{methods:?}");
    assert!(
        !methods.iter().any(|m| m == "session/new" || m == "session/prompt"),
        "{methods:?}"
    );
    host.abort();
    collector.stop().await;
}

/// An adapter that has limits only once a session exists (Claude's) gets
/// one, but no prompt, and nothing of it shows: no session is listed.
#[tokio::test]
async fn an_adapter_that_needs_a_session_gets_one_the_operator_never_sees() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let script = FakeScript {
        quota_needs_session: true,
        ..reporting(35.0, &log)
    };
    let host = start_host(collector.addr, &dir.path().join("host"), &[("fake", &script)]);
    wait_host_connected(&c, &collector).await;
    let usage = wait_for_card(&c, &collector).await;
    assert_eq!(usage.accounts[0].pools[0].meters[0].used_percent, Some(35.0));
    assert!(sessions(&c, &collector).await.is_empty());
    let methods = logged(&log);
    assert_eq!(methods.iter().filter(|m| *m == "session/new").count(), 1, "{methods:?}");
    assert!(!methods.iter().any(|m| m == "session/prompt"), "{methods:?}");
    host.abort();
    collector.stop().await;
}

/// Two refreshes at once make one read of the host; both get its result.
#[tokio::test]
async fn two_refreshes_at_once_join_one_read() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start_eager(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let script = FakeScript {
        quota_delay_ms: Some(1500),
        ..reporting(10.0, &log)
    };
    let host = start_host(collector.addr, &dir.path().join("host"), &[("fake", &script)]);
    wait_host_connected(&c, &collector).await;
    wait_for_card(&c, &collector).await;
    let before = logged(&log).iter().filter(|m| *m == "quota/status").count();
    assert_eq!(before, 1);
    let (first, second) = tokio::join!(refresh(&c, &collector, json!({})), refresh(&c, &collector, json!({})));
    for usage in [&first, &second] {
        let read = read_of(usage, "fake");
        assert_eq!(read.outcome, QuotaReadOutcome::Read, "{read:?}");
        assert_eq!(read.code, None);
        assert_eq!(usage.accounts.len(), 1);
    }
    let after = logged(&log).iter().filter(|m| *m == "quota/status").count();
    assert_eq!(after, 2, "the connect read and one joined read");
    host.abort();
    collector.stop().await;
}

/// Within the minimum interval a refresh reads nothing again, whatever
/// age the caller accepts; the card stays as it was.
#[tokio::test]
async fn a_refresh_within_the_minimum_interval_reads_nothing_again() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let host = start_host(
        collector.addr,
        &dir.path().join("host"),
        &[("fake", &reporting(20.0, &log))],
    );
    wait_host_connected(&c, &collector).await;
    let first = wait_for_card(&c, &collector).await;
    let again = refresh(&c, &collector, json!({})).await;
    assert_eq!(read_of(&again, "fake").outcome, QuotaReadOutcome::Fresh);
    let opened = refresh(&c, &collector, json!({"max_age_secs": 900})).await;
    assert_eq!(read_of(&opened, "fake").outcome, QuotaReadOutcome::Fresh);
    assert_eq!(opened.accounts[0].reported_at, first.accounts[0].reported_at);
    assert_eq!(logged(&log).iter().filter(|m| *m == "quota/status").count(), 1);
    host.abort();
    collector.stop().await;
}

/// A host of 0.19.0 or earlier, from before the capability: it announces
/// its agents but not `quota_read`, so the collector sends it no `read_quota`, after it
/// connects or on refresh, and the refresh names no read of it.
#[tokio::test]
async fn a_host_without_the_capability_gets_no_frame() {
    let dir = tempfile::tempdir().unwrap();
    let collector = Collector::start_eager(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let (ws, response) = tokio_tungstenite::connect_async(format!("ws://{}/api/hosts/ws", collector.addr))
        .await
        .unwrap();
    let nonce = hex::decode(response.headers()[HELLO_NONCE_HEADER].to_str().unwrap()).unwrap();
    let (mut sink, mut stream) = ws.split();
    let send = |frame: HostFrame| {
        let text = serde_json::to_string(&frame).unwrap();
        async move { Message::text(text) }
    };
    sink.send(
        send(HostFrame::Hello {
            runtime_profiles: Default::default(),
            protocol_version: PROTOCOL_VERSION.into(),
            host_version: "test".into(),
            host_id: HOST.into(),
            proof: host_key().sign_hello(&nonce, HOST, PROTOCOL_VERSION),
            capabilities: Capabilities(vec![Capability::AgentSwitch, Capability::UnstableQuota]),
            workspace_roots: vec![],
            attached_sessions: vec![],
            mcp_isolation: Default::default(),
        })
        .await,
    )
    .await
    .unwrap();
    sink.send(send(HostFrame::ResendComplete).await).await.unwrap();
    // The collector asks where the agents stand; the host says: one, ready.
    let request_id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<CollectorFrame>(&text).unwrap() {
                    CollectorFrame::ListAgents { request_id } => return request_id,
                    CollectorFrame::ReadQuota { .. } => panic!("read_quota sent to a host without the capability"),
                    _ => {}
                },
                Some(Ok(_)) => {}
                other => panic!("collector connection ended: {other:?}"),
            }
        }
    })
    .await
    .expect("list_agents");
    sink.send(
        send(HostFrame::Agents {
            request_id: Some(request_id),
            fixed: true,
            agents: vec![AgentReport {
                agent: "fake".into(),
                enabled: true,
                state: AgentState::Ready,
                launchable: true,
                progress: None,
                version: None,
                download_size: None,
                auth: AgentAuth::Unknown,
                own_cli: false,
                mcp_isolation: McpIsolation::None,
                runtime_profile: hennery_proto::delegation_host::RuntimeProfile::Generic,
                note: None,
            }],
        })
        .await,
    )
    .await
    .unwrap();
    wait_host_connected(&c, &collector).await;
    let usage = refresh(&c, &collector, json!({})).await;
    assert!(usage.reads.is_empty(), "{:?}", usage.reads);
    assert!(usage.accounts.is_empty());
    // Nothing but acks and pings reach the host meanwhile.
    let quiet = tokio::time::timeout(Duration::from_millis(700), async {
        while let Some(Ok(message)) = stream.next().await {
            if let Message::Text(text) = message
                && let Ok(CollectorFrame::ReadQuota { .. }) = serde_json::from_str::<CollectorFrame>(&text)
            {
                return false;
            }
        }
        true
    })
    .await;
    assert!(quiet.unwrap_or(true), "a read_quota reached the old host");
    collector.stop().await;
}

/// A refresh whose adapter crashes leaves the card from the reading
/// before, and says which agent on which host could not be read.
#[tokio::test]
async fn a_failed_read_keeps_the_last_reading() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start_eager(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let host = start_host(
        collector.addr,
        &dir.path().join("host"),
        &[("fake", &reporting(44.0, &log))],
    );
    wait_host_connected(&c, &collector).await;
    let good = wait_for_card(&c, &collector).await;
    host.abort();
    wait_for("host gone", || async {
        (!collector.state.hub.is_ready(HOST)).then_some(())
    })
    .await;
    // The same host again, its adapter now exiting instead of answering.
    let crashing = FakeScript {
        quota_exit: true,
        ..reporting(44.0, &log)
    };
    let host = start_host(collector.addr, &dir.path().join("host"), &[("fake", &crashing)]);
    wait_host_connected(&c, &collector).await;
    wait_agents_known(&collector, 1).await;
    let failed = refresh(&c, &collector, json!({})).await;
    let read = read_of(&failed, "fake");
    assert_eq!(read.outcome, QuotaReadOutcome::Failed, "{read:?}");
    assert_eq!(read.code.as_deref(), Some("adapter_failed"));
    assert_eq!(failed.accounts.len(), 1, "the card stays");
    assert_eq!(failed.accounts[0].reported_at, good.accounts[0].reported_at);
    assert_eq!(failed.accounts[0].pools[0].meters[0].used_percent, Some(44.0));
    assert_eq!(failed.hats[0].observed_at, good.hats[0].observed_at);
    host.abort();
    collector.stop().await;
}

/// The host disconnects while a read is under way: the read fails as the
/// host being offline and the card stays.
#[tokio::test]
async fn a_host_gone_mid_read_fails_the_read_and_keeps_the_card() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start_eager(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let slow = FakeScript {
        quota_delay_ms: Some(1500),
        ..reporting(51.0, &log)
    };
    let host = start_host(collector.addr, &dir.path().join("host"), &[("fake", &slow)]);
    wait_host_connected(&c, &collector).await;
    let good = wait_for_card(&c, &collector).await;
    let pending = tokio::spawn({
        let c = c.clone();
        let url = collector.url("/api/usage/accounts/refresh");
        async move {
            c.post(url)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .json::<UsageAccounts>()
                .await
                .unwrap()
        }
    });
    wait_for("the read in flight", || async {
        collector.state.quota_reads.is_reading(HOST, "fake").then_some(())
    })
    .await;
    host.abort();
    let failed = pending.await.unwrap();
    let read = read_of(&failed, "fake");
    assert_eq!(read.outcome, QuotaReadOutcome::Failed, "{read:?}");
    assert_eq!(read.code.as_deref(), Some("host_offline"));
    assert_eq!(failed.accounts.len(), 1);
    assert_eq!(failed.accounts[0].reported_at, good.accounts[0].reported_at);
    collector.stop().await;
}

/// An adapter without limits is passed over without a word; an adapter
/// that answers with nothing is a failure that stores nothing. Neither
/// makes a card.
#[tokio::test]
async fn an_adapter_without_limits_is_quiet_and_an_empty_answer_stores_nothing() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let collector = Collector::start_eager(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let without = FakeScript::default();
    let hollow = FakeScript {
        quota_status: Some(json!({"pools": []})),
        ..Default::default()
    };
    let host = start_host(
        collector.addr,
        &dir.path().join("host"),
        &[("fake", &without), ("hollow", &hollow)],
    );
    wait_host_connected(&c, &collector).await;
    wait_agents_known(&collector, 2).await;
    let usage = refresh(&c, &collector, json!({})).await;
    let without = read_of(&usage, "fake");
    assert_eq!(without.outcome, QuotaReadOutcome::Unsupported, "{without:?}");
    assert_eq!(without.code, None);
    let hollow = read_of(&usage, "hollow");
    assert_eq!(hollow.outcome, QuotaReadOutcome::Failed, "{hollow:?}");
    assert_eq!(hollow.code.as_deref(), Some("empty"));
    assert!(usage.accounts.is_empty());
    assert!(usage.hats.is_empty());
    host.abort();
    collector.stop().await;
}

/// After a host connects, an agent whose adapter has no limits is tried
/// once; a reconnect within five minutes launches its adapter for no
/// second try (decision 5: a minimum interval after host start), while
/// Refresh tries it again at once.
#[tokio::test]
async fn a_reconnect_soon_after_does_not_try_an_adapter_without_limits_again() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let collector = Collector::start_eager(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let spawns = dir.path().join("spawns");
    // Counts adapter launches, then becomes the fake adapter.
    let counting = AgentCommand {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            format!(
                "echo spawned >> {}; exec {}",
                spawns.display(),
                env!("CARGO_BIN_EXE_hennery-fake-acp")
            ),
        ],
        env: vec![(
            SCRIPT_ENV.into(),
            serde_json::to_string(&FakeScript::default()).unwrap(),
        )],
    };
    let launches = || std::fs::read_to_string(&spawns).map(|s| s.lines().count()).unwrap_or(0);
    let host = start_host_with(
        collector.addr,
        &dir.path().join("host"),
        vec![("fake".to_string(), counting.clone())],
    );
    wait_host_connected(&c, &collector).await;
    wait_agents_known(&collector, 1).await;
    wait_for("the try at connect", || async { (launches() == 1).then_some(()) }).await;
    wait_for("the try over", || async {
        (!collector.state.quota_reads.is_reading(HOST, "fake")).then_some(())
    })
    .await;
    host.abort();
    let _ = host.await;
    wait_host_gone(&c, &collector).await;
    let host = start_host_with(
        collector.addr,
        &dir.path().join("host"),
        vec![("fake".to_string(), counting)],
    );
    wait_host_connected(&c, &collector).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(launches(), 1, "no second try on the reconnect");
    let usage = refresh(&c, &collector, json!({})).await;
    assert_eq!(read_of(&usage, "fake").outcome, QuotaReadOutcome::Unsupported);
    assert_eq!(launches(), 2, "Refresh tries again");
    host.abort();
    collector.stop().await;
}

/// The one who asked for a refresh may be gone before the read is over
/// (a closed page, a locked phone): the read still ends on its own, its
/// answer is kept, and the next read of the pair is not blocked by it.
#[tokio::test]
async fn an_abandoned_refresh_still_finishes_the_read() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start_eager(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let slow = FakeScript {
        quota_delay_ms: Some(1200),
        ..reporting(33.0, &log)
    };
    let host = start_host(collector.addr, &dir.path().join("host"), &[("fake", &slow)]);
    wait_host_connected(&c, &collector).await;
    let first = wait_for_card(&c, &collector).await;
    let abandoned = tokio::spawn({
        let state = collector.state.clone();
        async move { state.quota_reads.refresh(&state, Some(Duration::ZERO), None).await }
    });
    wait_for("the read under way", || async {
        collector.state.quota_reads.is_reading(HOST, "fake").then_some(())
    })
    .await;
    abandoned.abort();
    assert!(abandoned.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(5), async {
        while collector.state.quota_reads.is_reading(HOST, "fake") {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the read ends with nobody waiting for it");
    let rows = collector.state.store.host_quota_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].reported_at > first.accounts[0].reported_at,
        "the answer was kept"
    );
    let again = refresh(&c, &collector, json!({})).await;
    assert_eq!(read_of(&again, "fake").outcome, QuotaReadOutcome::Read);
    host.abort();
    collector.stop().await;
}

/// An account that answers with no limits keeps the limits it last
/// reported, with their own time, and the read is `empty`; an account
/// never seen with any is kept as it answered, with no failure.
#[tokio::test]
async fn an_answer_without_limits_leaves_the_accounts_last_ones() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start_eager(&dir.path().join("hennery.db")).await;
    let c = client(&collector);
    let host = start_host(
        collector.addr,
        &dir.path().join("host"),
        &[("fake", &reporting(44.0, &log)), ("other", &reporting(44.0, &log))],
    );
    wait_host_connected(&c, &collector).await;
    let good = wait_for("both cards", || async {
        let usage = usage(&c, &collector).await;
        (usage.accounts.len() == 2).then_some(usage)
    })
    .await;
    host.abort();
    wait_for("host gone", || async {
        (!collector.state.hub.is_ready(HOST)).then_some(())
    })
    .await;
    // The same accounts, now with no limits; `other` signed in elsewhere.
    let hollow = FakeScript {
        quota_status: Some(json!({"pools": []})),
        ..reporting(44.0, &log)
    };
    let elsewhere = FakeScript {
        auth_status: Some(json!({"state":"authenticated","accounts":[
            {"label":"Claude Team","email":"other@example.com","active":true}
        ]})),
        ..hollow.clone()
    };
    let host = start_host(
        collector.addr,
        &dir.path().join("host"),
        &[("fake", &hollow), ("other", &elsewhere)],
    );
    wait_host_connected(&c, &collector).await;
    wait_agents_known(&collector, 2).await;
    let after = refresh(&c, &collector, json!({})).await;
    let kept = read_of(&after, "fake");
    assert_eq!(kept.outcome, QuotaReadOutcome::Failed, "{kept:?}");
    assert_eq!(kept.code.as_deref(), Some("empty"));
    assert_eq!(read_of(&after, "other").outcome, QuotaReadOutcome::Read);
    let card = |usage: &UsageAccounts, id: &str| usage.accounts.iter().find(|a| a.id == id).cloned();
    let fake = card(&after, "fake:me@example.com").expect("the card stays");
    let before = card(&good, "fake:me@example.com").unwrap();
    assert_eq!(fake.pools[0].meters[0].used_percent, Some(44.0));
    assert_eq!(fake.reported_at, before.reported_at, "with its own time");
    assert!(
        card(&after, "other:me@example.com").is_none(),
        "another account than before: replaced"
    );
    let other = card(&after, "other:other@example.com").expect("an account never seen with limits is kept");
    assert!(other.pools.is_empty());
    host.abort();
    collector.stop().await;
}
