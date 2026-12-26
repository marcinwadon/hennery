//! `usage_limits` on the external MCP: a real collector (in process), real
//! hosts (in process) and the fake adapter as a child process. A client
//! reads the accounts' limits and the places (hat, host, agent) that bill
//! them within its grant alone; a refresh needs session control, waits a
//! bounded time and marks a slow read `pending`; nothing of an account but
//! its agent and plan goes out.

use futures::{SinkExt, StreamExt};
use hennery_host::identity::HostKey;
use hennery_host::{AgentCommand, HostConfig};
use hennery_kernel::hats::HatChange;
use hennery_kernel::hosts::{Enrollment, Hosts};
use hennery_kernel::operator::Operator;
use hennery_proto::frames::{
    AgentAuth, AgentReport, AgentState, Capabilities, Capability, CollectorFrame, HostFrame, McpIsolation,
};
use hennery_proto::{HELLO_NONCE_HEADER, PROTOCOL_VERSION};
use hennery_sessions::external_clients::{GrantScope, NewClient, RootGrant};
use hennery_sessions::quota_reads::QuotaReads;
use hennery_sessions::{AppState, store::Store};
use hennery_testkit::{FakeScript, SCRIPT_ENV};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const HOST: &str = "host-1";
const OTHER: &str = "host-2";

fn host_key(host: &str) -> HostKey {
    HostKey::from_seed(if host == HOST { [1; 32] } else { [2; 32] })
}

fn pair(hosts: &Hosts, host: &str) {
    let enrollment = Enrollment {
        public_key: host_key(host).public_key_hex(),
        name: host.into(),
        host_version: "test".into(),
        platform: "test".into(),
    };
    hosts.register(host, &enrollment, 0).unwrap();
}

struct Collector {
    addr: SocketAddr,
    state: AppState,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    http: reqwest::Client,
}

impl Collector {
    /// A collector with `hosts` paired, reading again whenever asked.
    async fn start(db: &Path, hosts: &[&str]) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let paired = Hosts::open(db).unwrap();
        for host in hosts {
            pair(&paired, host);
        }
        let mut state = AppState::new(Store::open(db).unwrap(), paired, Operator::open(db).unwrap());
        state.quota_reads = std::sync::Arc::new(QuotaReads::new(Duration::ZERO, Duration::from_secs(45)));
        let _operator = hennery_testkit::operator_client(&state.operator);
        let task = tokio::spawn(hennery_sessions::serve(listener, state.clone()));
        Self {
            addr,
            state,
            task,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    async fn stop(self) {
        self.state.shutdown.cancel();
        self.task.await.unwrap().unwrap();
    }

    fn default_hat(&self) -> String {
        self.state.hosts.host(HOST).unwrap().unwrap().default_hat_id
    }

    fn new_hat(&self, name: &str) -> String {
        match self.state.hosts.create_hat(name, None, 0).unwrap() {
            HatChange::Done(hat) => hat.id,
            other => panic!("{other:?}"),
        }
    }

    /// A grant of `hats` on `hosts` (whole), with the consents given.
    fn grant(&self, hats: &[&str], hosts: &[&str], metadata: bool, control: bool) -> (String, String) {
        let (client, token) = self
            .state
            .store
            .issue_external_client(&NewClient {
                label: "dispatcher".into(),
                scope: Some(GrantScope {
                    hat_ids: hats.iter().map(|h| h.to_string()).collect(),
                    all_hats: false,
                    roots: hosts
                        .iter()
                        .map(|host| RootGrant {
                            host_id: host.to_string(),
                            root: "/".into(),
                        })
                        .collect(),
                    all_hosts: false,
                }),
                read_metadata: metadata,
                control_sessions: control,
                expires_in_days: 1,
                ..Default::default()
            })
            .unwrap();
        (client.client_id, token)
    }

    /// A grant of every hat and every host, with both consents.
    fn grant_all(&self) -> String {
        self.state
            .store
            .issue_external_client(&NewClient {
                label: "dispatcher".into(),
                scope: Some(GrantScope {
                    hat_ids: vec![],
                    all_hats: true,
                    roots: vec![],
                    all_hosts: true,
                }),
                read_metadata: true,
                control_sessions: true,
                expires_in_days: 1,
                ..Default::default()
            })
            .unwrap()
            .1
    }

    async fn raw(&self, token: &str, method: &str, params: Value) -> reqwest::Response {
        self.http
            .post(format!("http://{}/mcp/external/hennery", self.addr))
            .bearer_auth(token)
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
    }

    async fn call_raw(&self, token: &str, args: Value) -> reqwest::Response {
        self.raw(token, "tools/call", json!({"name":"usage_limits","arguments":args}))
            .await
    }

    /// The tool's `data`, or a panic with the body.
    async fn limits(&self, token: &str, args: Value) -> Value {
        let response = self.call_raw(token, args).await;
        assert_eq!(response.status(), 200);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["result"]["isError"], false, "{body}");
        body["result"]["structuredContent"]["data"].clone()
    }

    /// The error code of a refused call.
    async fn refused(&self, token: &str, args: Value) -> String {
        let response = self.call_raw(token, args).await;
        assert_eq!(response.status(), 200);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["result"]["isError"], true, "{body}");
        body["result"]["content"][0]["text"].as_str().unwrap().to_owned()
    }

    async fn tools(&self, token: &str) -> Vec<Value> {
        let body: Value = self.raw(token, "tools/list", json!({})).await.json().await.unwrap();
        body["result"]["tools"].as_array().unwrap().clone()
    }
}

fn fake(script: &FakeScript) -> AgentCommand {
    let mut command = AgentCommand::parse(env!("CARGO_BIN_EXE_hennery-fake-acp")).unwrap();
    command
        .env
        .push((SCRIPT_ENV.into(), serde_json::to_string(script).unwrap()));
    command
}

/// A real host `host` whose agents are fake adapters with their scripts.
fn start_host(
    collector: SocketAddr,
    dir: &Path,
    host: &str,
    agents: &[(&str, &FakeScript)],
) -> tokio::task::JoinHandle<()> {
    let mut cfg = HostConfig::new(
        format!("ws://{collector}/api/hosts/ws"),
        host,
        host_key(host),
        dir.join(host),
    );
    cfg.reconnect_min = Duration::from_millis(100);
    cfg.reconnect_max = Duration::from_millis(500);
    cfg.roster = hennery_host::roster::Roster::fixed(
        agents
            .iter()
            .map(|(name, script)| (name.to_string(), fake(script)))
            .collect(),
        Default::default(),
        None,
    );
    tokio::spawn(async move {
        hennery_host::run(cfg).await.unwrap();
    })
}

/// A host written by hand over the socket: `hello` with `capabilities`,
/// then the `agents` report it is asked for, then silence. For a host of
/// an older version and for agents in states the fake cannot be in.
async fn raw_host(
    collector: SocketAddr,
    capabilities: Vec<Capability>,
    agents: Vec<AgentReport>,
) -> tokio::task::JoinHandle<()> {
    let (ws, response) = tokio_tungstenite::connect_async(format!("ws://{collector}/api/hosts/ws"))
        .await
        .unwrap();
    let nonce = hex::decode(response.headers()[HELLO_NONCE_HEADER].to_str().unwrap()).unwrap();
    let (mut sink, mut stream) = ws.split();
    let text = |frame: HostFrame| Message::text(serde_json::to_string(&frame).unwrap());
    sink.send(text(HostFrame::Hello {
        runtime_profiles: Default::default(),
        protocol_version: PROTOCOL_VERSION.into(),
        host_version: "test".into(),
        host_id: HOST.into(),
        proof: host_key(HOST).sign_hello(&nonce, HOST, PROTOCOL_VERSION),
        capabilities: Capabilities(capabilities),
        workspace_roots: vec![],
        attached_sessions: vec![],
        mcp_isolation: Default::default(),
    }))
    .await
    .unwrap();
    sink.send(text(HostFrame::ResendComplete)).await.unwrap();
    tokio::spawn(async move {
        while let Some(Ok(message)) = stream.next().await {
            if let Message::Text(body) = message
                && let Ok(CollectorFrame::ListAgents { request_id }) = serde_json::from_str::<CollectorFrame>(&body)
            {
                sink.send(text(HostFrame::Agents {
                    request_id: Some(request_id),
                    fixed: true,
                    agents: agents.clone(),
                }))
                .await
                .unwrap();
            }
        }
    })
}

fn agent_report(agent: &str, enabled: bool, launchable: bool, auth: AgentAuth) -> AgentReport {
    AgentReport {
        agent: agent.into(),
        enabled,
        state: if !enabled {
            AgentState::Off
        } else if launchable {
            AgentState::Ready
        } else {
            AgentState::Failed
        },
        launchable,
        progress: None,
        version: None,
        download_size: None,
        auth,
        own_cli: false,
        mcp_isolation: McpIsolation::None,
        runtime_profile: hennery_proto::delegation_host::RuntimeProfile::Generic,
        note: None,
    }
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

async fn wait_connected(collector: &Collector, host: &str) {
    wait_for("host connection", || async {
        collector.state.hub.is_ready(host).then_some(())
    })
    .await;
}

/// Until the connect-time reads of `host` are over: its agents known and
/// none of them being read.
async fn wait_settled(collector: &Collector, host: &str, agents: &[&str]) {
    wait_for("the host's agents", || async {
        let report = collector.state.store.host_agents(host).ok().flatten()?;
        (report.agents.len() == agents.len()).then_some(())
    })
    .await;
    wait_for("the connect reads", || async {
        let reading = agents.iter().any(|a| collector.state.quota_reads.is_reading(host, a));
        (!reading).then_some(())
    })
    .await;
}

fn logged(log: &Path, method: &str) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["method"] == method)
        .count()
}

fn claude_like(percent: f64, log: &Path) -> FakeScript {
    FakeScript {
        quota_status: Some(json!({"pools":[{"poolId":"plan","label":"Plan usage","meters":[
            {"meterId":"five_hour","label":"5-hour limit","usedPercent":percent,"window":"PT5H","resetsAt":"2099-01-01T00:00:00Z"},
            {"meterId":"seven_day","label":"7-day limit","usedPercent":12.0,"window":"P7D","resetsAt":"2020-01-01T00:00:00Z"}
        ]}]})),
        auth_status: Some(json!({"state":"authenticated","accounts":[
            {"label":"Claude Max","email":"me@example.com","active":true,"_meta":{"claudeCode":{"kind":"claude_ai","plan":"max","organization":"Acme Corp"}}}
        ]})),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

fn codex_like(log: &Path) -> FakeScript {
    FakeScript {
        quota_status: Some(json!({"pools":[
            {"poolId":"codex","meters":[{"meterId":"primary","label":"Weekly limit","usedPercent":4,"window":"P7D","resetsAt":"2099-01-01T00:00:00Z"}]},
            {"poolId":"credits","label":"Credits","state":"exhausted","meters":[{"meterId":"balance","unit":"credits","remaining":0,"status":"exceeded"}]}
        ]})),
        auth_status: Some(json!({"state":"authenticated","accounts":[
            {"label":"ChatGPT Plus","active":true,"_meta":{"codex":{"plan":"plus"}}}
        ]})),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

/// The place of `agent` on `host` that stands for `hat`.
fn place<'a>(limits: &'a Value, hat: &str, host: &str, agent: &str) -> &'a Value {
    limits["places"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| {
            p["host_id"] == host && p["agent"] == agent && p["hat_ids"].as_array().unwrap().iter().any(|h| h == hat)
        })
        .unwrap_or_else(|| panic!("no place {hat}/{host}/{agent} in {limits}"))
}

fn account_of<'a>(limits: &'a Value, agent: &str) -> &'a Value {
    limits["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent"] == agent)
        .unwrap_or_else(|| panic!("no account of {agent} in {limits}"))
}

/// The whole answer carries nothing of the account but its plan.
fn assert_private(limits: &Value) {
    let text = limits.to_string();
    for secret in [
        "example.com",
        "me@",
        "Acme",
        "Claude Max",
        "ChatGPT Plus",
        "claude:",
        "fake:",
        "token",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}

/// A full grant reads every account with the places that bill it, the
/// meters as the web shows them (a balance apart, a reset that passed
/// as renewed), the places' state, and the tool is listed as it should
/// be, with `session_usage` pointing at it.
#[tokio::test]
async fn a_full_grant_reads_accounts_places_and_the_tools_say_so() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start(&dir.path().join("hennery.db"), &[HOST]).await;
    let hat = collector.default_hat();
    let host = start_host(
        collector.addr,
        dir.path(),
        HOST,
        &[("fake", &claude_like(62.0, &log)), ("codex", &codex_like(&log))],
    );
    wait_connected(&collector, HOST).await;
    wait_settled(&collector, HOST, &["fake", "codex"]).await;
    let (_, token) = collector.grant(&[&hat], &[HOST], true, true);
    let tools = collector.tools(&token).await;
    let tool = tools.iter().find(|t| t["name"] == "usage_limits").expect("listed");
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains("session_create") && description.contains("never zero"));
    assert_eq!(
        tool["annotations"]["readOnlyHint"], false,
        "with control it may start a read"
    );
    assert_eq!(tool["inputSchema"]["properties"]["max_age_secs"]["minimum"], 30);
    let usage = tools.iter().find(|t| t["name"] == "session_usage").unwrap();
    assert!(usage["description"].as_str().unwrap().contains("usage_limits"));
    let limits = collector.limits(&token, json!({})).await;
    assert_private(&limits);
    assert_eq!(limits["refreshed"], false);
    assert_eq!(limits["pending"], 0);
    assert_eq!(limits["accounts"].as_array().unwrap().len(), 2);
    let claude = account_of(&limits, "fake");
    assert_eq!(claude["plan"], "max");
    assert_eq!(claude["source"], "host");
    assert!(claude["id"].as_str().unwrap().starts_with("acct_"));
    assert!(claude["age_secs"].as_u64().is_some());
    let meters = claude["meters"].as_array().unwrap();
    assert_eq!(meters.len(), 2);
    assert_eq!(meters[0]["meter_id"], "five_hour");
    assert_eq!(meters[0]["used_percent"], 62.0);
    assert_eq!(meters[0]["renewed"], false);
    assert_eq!(meters[1]["renewed"], true, "a reset in 2020 has passed");
    assert_eq!(
        meters[1]["used_percent"],
        Value::Null,
        "no percentage for a renewed limit"
    );
    assert_eq!(meters[1]["last_used_percent"], 12.0);
    assert_eq!(meters[1]["status"], "unknown");
    assert_eq!(claude["balances"], json!([]));
    assert_eq!(
        claude["used_by"],
        json!([{"host_id":HOST,"agent":"fake","hat_ids":[hat]}])
    );
    let codex = account_of(&limits, "codex");
    assert_eq!(codex["plan"], "plus");
    assert_eq!(codex["meters"].as_array().unwrap().len(), 1, "the balance is no meter");
    assert_eq!(codex["meters"][0]["used_percent"], 4.0);
    assert_eq!(codex["balances"][0]["remaining"], 0.0);
    assert_eq!(codex["balances"][0]["exhausted"], true);
    assert_eq!(codex["balances"][0]["unit"], "credits");
    assert_eq!(
        limits["hosts"],
        json!([{"host_id":HOST,"connected":true,"quota_read":true,"agents_reported_at":limits["hosts"][0]["agents_reported_at"]}])
    );
    assert!(limits["hosts"][0]["agents_reported_at"].is_string());
    let fake_place = place(&limits, &hat, HOST, "fake");
    assert_eq!(fake_place["reading"], "reported");
    assert_eq!(fake_place["account_id"], claude["id"]);
    assert_eq!(fake_place["agent_enabled"], true);
    assert_eq!(fake_place["launchable"], true);
    // The host tells a sign-in from sessions, not from a limit read: until
    // one runs, the place is `unknown` there, while `reading` says the
    // adapter named an account.
    assert_eq!(fake_place["signed_in"], "unknown");
    assert_eq!(fake_place["host_connected"], true);
    assert_eq!(fake_place["source"], "host");
    assert!(fake_place.get("read").is_none(), "no refresh asked: {fake_place}");
    // A refresh with the youngest age: fresh (read seconds ago).
    let again = collector.limits(&token, json!({"max_age_secs":3600})).await;
    assert_eq!(again["refreshed"], true);
    assert_eq!(place(&again, &hat, HOST, "fake")["read"], json!({"outcome":"fresh"}));
    assert_eq!(logged(&log, "quota/status"), 2, "the connect reads only");
    // Filters: an unknown hat or host is not found; bounds hold.
    assert_eq!(
        collector.refused(&token, json!({"hat_id":"hat-other"})).await,
        "not_found"
    );
    assert_eq!(collector.refused(&token, json!({"host_id":OTHER})).await, "not_found");
    assert_eq!(
        collector.refused(&token, json!({"max_age_secs":5})).await,
        "invalid_arguments"
    );
    assert_eq!(
        collector.refused(&token, json!({"max_age_secs":100000})).await,
        "invalid_arguments"
    );
    assert_eq!(
        collector.refused(&token, json!({"spoof":true})).await,
        "invalid_arguments"
    );
    let only_codex = collector.limits(&token, json!({"agent":"codex"})).await;
    assert_eq!(only_codex["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(only_codex["places"].as_array().unwrap().len(), 1);
    host.abort();
    collector.stop().await;
}

/// A client granted one hat and one host sees that hat's places on that
/// host, the account they bill with that one place, and nothing that
/// says another hat or host exists; one granted the other hat sees the
/// same account under the same id. A client without metadata consent
/// is not offered the tool and is refused; one without control may read
/// but not refresh.
#[tokio::test]
async fn a_narrowed_grant_sees_only_its_places_and_consent_gates_the_refresh() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start(&dir.path().join("hennery.db"), &[HOST, OTHER]).await;
    let hat_a = collector.default_hat();
    let hat_b = collector.new_hat("Work");
    let host = start_host(collector.addr, dir.path(), HOST, &[("fake", &claude_like(50.0, &log))]);
    let other = start_host(collector.addr, dir.path(), OTHER, &[("fake", &claude_like(50.0, &log))]);
    wait_connected(&collector, HOST).await;
    wait_connected(&collector, OTHER).await;
    wait_settled(&collector, HOST, &["fake"]).await;
    wait_settled(&collector, OTHER, &["fake"]).await;
    let (_, wide) = collector.grant(&[&hat_a, &hat_b], &[HOST, OTHER], true, true);
    let all = collector.limits(&wide, json!({})).await;
    assert_private(&all);
    assert_eq!(all["accounts"].as_array().unwrap().len(), 1, "one account on two hosts");
    let mut both = vec![hat_a.clone(), hat_b.clone()];
    both.sort();
    assert_eq!(
        all["accounts"][0]["used_by"],
        json!([{"host_id":HOST,"agent":"fake","hat_ids":both},{"host_id":OTHER,"agent":"fake","hat_ids":both}]),
        "one place per host and agent, for both hats"
    );
    assert_eq!(all["places"].as_array().unwrap().len(), 2);
    assert!(
        all["places"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["hat_ids"] == json!(both))
    );
    assert_eq!(all["hosts"].as_array().unwrap().len(), 2);
    let (_, narrow) = collector.grant(&[&hat_b], &[OTHER], true, false);
    let some = collector.limits(&narrow, json!({})).await;
    assert_private(&some);
    let text = some.to_string();
    assert!(!text.contains(&hat_a) && !text.contains(HOST), "{text}");
    assert_eq!(some["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(some["accounts"][0]["id"], all["accounts"][0]["id"], "the same id");
    assert_eq!(
        some["accounts"][0]["used_by"],
        json!([{"host_id":OTHER,"agent":"fake","hat_ids":[hat_b]}])
    );
    assert_eq!(some["places"].as_array().unwrap().len(), 1);
    assert_eq!(some["places"][0]["hat_ids"], json!([hat_b]));
    // The wide client asking for one hat is told that hat alone.
    let one = collector.limits(&wide, json!({"hat_id":hat_a})).await;
    assert_eq!(one["places"].as_array().unwrap().len(), 2);
    assert!(
        one["places"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["hat_ids"] == json!([hat_a]))
    );
    assert_eq!(one["accounts"][0]["used_by"][0]["hat_ids"], json!([hat_a]));
    assert_eq!(some["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(collector.refused(&narrow, json!({"hat_id":hat_a})).await, "not_found");
    assert_eq!(collector.refused(&narrow, json!({"host_id":HOST})).await, "not_found");
    // Reading is metadata; refreshing is control.
    let refresh = collector.call_raw(&narrow, json!({"max_age_secs":60})).await;
    assert_eq!(refresh.status(), 403);
    assert!(
        refresh.headers()["www-authenticate"]
            .to_str()
            .unwrap()
            .contains("hennery:sessions:control")
    );
    let tool = collector
        .tools(&narrow)
        .await
        .into_iter()
        .find(|t| t["name"] == "usage_limits")
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    let (_, discover) = collector.grant(&[&hat_b], &[OTHER], false, false);
    assert!(
        !collector
            .tools(&discover)
            .await
            .iter()
            .any(|t| t["name"] == "usage_limits")
    );
    assert_eq!(collector.call_raw(&discover, json!({})).await.status(), 403);
    assert_eq!(logged(&log, "quota/status"), 2, "no client read a host");
    host.abort();
    other.abort();
    collector.stop().await;
}

/// What stands in the way of a session is said per place and per host:
/// a host that is offline, one too old to be read outside a session, an
/// agent that is off or not launchable, one that is signed out, one
/// never read; and a refresh that names an agent says why it was not
/// read.
#[tokio::test]
async fn an_offline_old_or_unready_place_says_so() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start(&dir.path().join("hennery.db"), &[HOST, OTHER]).await;
    let hat = collector.default_hat();
    let (_, token) = collector.grant(&[&hat], &[HOST, OTHER], true, true);
    // host-2 never connects.
    let signed_out = FakeScript {
        quota_status: Some(json!({"pools": []})),
        auth_status: Some(json!({"state":"unauthenticated","accounts":[]})),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let without_limits = FakeScript::default();
    let host = start_host(
        collector.addr,
        dir.path(),
        HOST,
        &[("out", &signed_out), ("plain", &without_limits)],
    );
    wait_connected(&collector, HOST).await;
    wait_settled(&collector, HOST, &["out", "plain"]).await;
    let limits = collector.limits(&token, json!({"max_age_secs":30})).await;
    assert_private(&limits);
    assert!(limits["accounts"].as_array().unwrap().is_empty(), "{limits}");
    let hosts = limits["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 2);
    let offline = hosts.iter().find(|h| h["host_id"] == OTHER).unwrap();
    assert_eq!(offline["connected"], false);
    assert_eq!(offline["agents_reported_at"], Value::Null);
    assert!(
        !limits["places"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["host_id"] == OTHER),
        "no agents known there: no place"
    );
    let out = place(&limits, &hat, HOST, "out");
    assert_eq!(out["reading"], "no_account");
    assert_eq!(out["account_id"], Value::Null);
    assert!(out["observed_at"].is_string());
    assert_eq!(out["read"]["outcome"], "fresh", "read at connect, seconds ago");
    let plain = place(&limits, &hat, HOST, "plain");
    assert_eq!(plain["reading"], "never_reported");
    assert_eq!(plain["signed_in"], "unknown");
    assert_eq!(plain["read"], json!({"outcome":"unsupported"}));
    // The offline host, asked by name for an agent: skipped, host offline.
    let asked = collector
        .limits(&token, json!({"host_id":OTHER,"agent":"fake","max_age_secs":30}))
        .await;
    assert!(asked["places"].as_array().unwrap().is_empty());
    assert_eq!(asked["hosts"][0]["connected"], false);
    host.abort();
    wait_for("host gone", || async {
        (!collector.state.hub.is_ready(HOST)).then_some(())
    })
    .await;
    // The same host, now a version from before `quota_read`, with one
    // agent off, one on but not launchable and one signed out.
    let old = raw_host(
        collector.addr,
        vec![Capability::AgentSwitch, Capability::UnstableQuota],
        vec![
            agent_report("off", false, false, AgentAuth::Unknown),
            agent_report("broken", true, false, AgentAuth::Unknown),
            agent_report("gone", true, true, AgentAuth::Missing),
        ],
    )
    .await;
    wait_connected(&collector, HOST).await;
    wait_settled(&collector, HOST, &["off", "broken", "gone"]).await;
    let limits = collector
        .limits(&token, json!({"host_id":HOST,"max_age_secs":30}))
        .await;
    let this = &limits["hosts"][0];
    assert_eq!(this["connected"], true);
    assert_eq!(this["quota_read"], false);
    let off = place(&limits, &hat, HOST, "off");
    assert_eq!(off["agent_enabled"], false);
    assert_eq!(off["launchable"], false);
    assert_eq!(off["reading"], "never_reported");
    assert!(
        off.get("read").is_none(),
        "a refresh of every agent passes it over: {off}"
    );
    let gone = place(&limits, &hat, HOST, "gone");
    assert_eq!(gone["signed_in"], "missing");
    assert_eq!(gone["agent_enabled"], true);
    // Named, each says why it was not read.
    for (agent, code) in [
        ("off", "host_without_quota_read"),
        ("broken", "host_without_quota_read"),
        ("gone", "host_without_quota_read"),
    ] {
        let one = collector
            .limits(&token, json!({"host_id":HOST,"agent":agent,"max_age_secs":30}))
            .await;
        assert_eq!(
            place(&one, &hat, HOST, agent)["read"],
            json!({"outcome":"skipped","code":code})
        );
    }
    old.abort();
    wait_for("host gone", || async {
        (!collector.state.hub.is_ready(HOST)).then_some(())
    })
    .await;
    // A current host whose agents are in those states.
    let current = raw_host(
        collector.addr,
        vec![
            Capability::AgentSwitch,
            Capability::UnstableQuota,
            Capability::QuotaRead,
        ],
        vec![
            agent_report("off", false, false, AgentAuth::Unknown),
            agent_report("broken", true, false, AgentAuth::Unknown),
        ],
    )
    .await;
    wait_connected(&collector, HOST).await;
    for (agent, code) in [
        ("off", "agent_off"),
        ("broken", "agent_not_launchable"),
        ("nobody", "unknown_agent"),
    ] {
        let one = collector
            .limits(&token, json!({"host_id":HOST,"agent":agent,"max_age_secs":30}))
            .await;
        if agent == "nobody" {
            assert!(one["places"].as_array().unwrap().is_empty(), "{one}");
            continue;
        }
        assert_eq!(
            place(&one, &hat, HOST, agent)["read"],
            json!({"outcome":"skipped","code":code})
        );
    }
    current.abort();
    collector.stop().await;
}

/// A refresh waits a bounded time: a slow adapter leaves the place
/// `pending`, the read goes on and the next call has its result; two
/// refreshes at once make one read; a grant revoked while a call waits
/// makes the answer a challenge, not data, while a hat added meanwhile
/// to a client with every hat changes nothing.
#[tokio::test]
async fn a_slow_read_is_pending_two_calls_join_and_a_revoked_grant_gets_nothing() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let collector = Collector::start(&dir.path().join("hennery.db"), &[HOST]).await;
    let hat = collector.default_hat();
    let slow = FakeScript {
        quota_delay_ms: Some(12_000),
        ..claude_like(20.0, &log)
    };
    let host = start_host(collector.addr, dir.path(), HOST, &[("fake", &slow)]);
    wait_connected(&collector, HOST).await;
    wait_for("the host's agents", || async {
        collector.state.store.host_agents(HOST).ok().flatten().map(|_| ())
    })
    .await;
    // The connect-time read is under way: a plain read says so.
    let token = collector.grant_all();
    let plain = collector.limits(&token, json!({})).await;
    assert_eq!(plain["pending"], 1);
    assert_eq!(place(&plain, &hat, HOST, "fake")["read"], json!({"outcome":"pending"}));
    assert_eq!(place(&plain, &hat, HOST, "fake")["reading"], "never_reported");
    // Two refreshes at once join the read in flight and both come back
    // within the bound with it pending; a third loses its grant while it
    // waits and gets a challenge instead of data.
    let (doomed_id, doomed) = collector.grant(&[&hat], &[HOST], true, true);
    let started = tokio::time::Instant::now();
    let revoke = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(collector.state.store.revoke_external_client(&doomed_id).unwrap());
        // A hat added while the every-hat client waits: not in this
        // answer, no reason to refuse it.
        collector.new_hat("Added");
    };
    let (first, second, doomed, ()) = tokio::join!(
        collector.limits(&token, json!({"max_age_secs":30})),
        collector.limits(&token, json!({"max_age_secs":30})),
        collector.call_raw(&doomed, json!({"max_age_secs":30})),
        revoke
    );
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(9) && waited < Duration::from_secs(12),
        "{waited:?}"
    );
    for limits in [&first, &second] {
        assert_eq!(limits["refreshed"], true);
        assert_eq!(limits["pending"], 1);
        assert_eq!(place(limits, &hat, HOST, "fake")["read"], json!({"outcome":"pending"}));
        assert_eq!(
            place(limits, &hat, HOST, "fake")["hat_ids"],
            json!([hat]),
            "the hat added meanwhile is not in it"
        );
        assert!(limits["accounts"].as_array().unwrap().is_empty());
    }
    assert_eq!(doomed.status(), 401, "revoked while waiting: a challenge, no data");
    assert_eq!(logged(&log, "quota/status"), 1, "one read for every caller");
    wait_for("the read over", || async {
        (!collector.state.quota_reads.is_reading(HOST, "fake")).then_some(())
    })
    .await;
    let after = collector.limits(&token, json!({})).await;
    assert_eq!(after["pending"], 0);
    assert_eq!(after["accounts"][0]["meters"][0]["used_percent"], 20.0);
    assert_eq!(place(&after, &hat, HOST, "fake")["reading"], "reported");
    assert!(place(&after, &hat, HOST, "fake").get("read").is_none());
    host.abort();
    collector.stop().await;
}
