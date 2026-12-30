//! The tools of `hennery_schedule`, over their MCP endpoint.
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use hennery_gateway::{api::GatewayState, key::MasterKey, scope::ProxyStore, session::GatewayMcp, store::GatewayStore};
use hennery_kernel::{
    hats::HatChange,
    hosts::{Enrollment, Hosts},
    operator::Operator,
    secret::unix_now,
};
use hennery_proto::frames::{
    AgentIsolation, Capabilities, Capability, CollectorFrame, McpIsolation, McpServer, SessionBody,
};
use hennery_sessions::{
    AppState,
    store::{McpContext, Store},
};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct World {
    _dir: tempfile::TempDir,
    app: AppState,
    gateway: GatewayState,
    hat: String,
    other: String,
    _receivers: Vec<tokio::sync::mpsc::UnboundedReceiver<CollectorFrame>>,
}
impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let hosts = Hosts::open(&db).unwrap();
        for (host, key) in [
            (
                "host",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            ),
            (
                "host2",
                "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            ),
        ] {
            hosts
                .register(
                    host,
                    &Enrollment {
                        public_key: key.into(),
                        name: host.into(),
                        host_version: "0".into(),
                        platform: "linux".into(),
                    },
                    1,
                )
                .unwrap();
            hosts
                .record_hello(host, "0", &Capabilities(vec![Capability::McpServers]), unix_now())
                .unwrap();
            hosts
                .record_mcp_isolation(
                    host,
                    &AgentIsolation([("claude".into(), McpIsolation::ClaudeStrict)].into()),
                )
                .unwrap();
        }
        let hat = hosts.host("host").unwrap().unwrap().default_hat_id;
        let HatChange::Done(other) = hosts.create_hat("Other", None, 1).unwrap() else {
            panic!()
        };
        let operator = Arc::new(Operator::open(&db).unwrap());
        let token = operator.issue_setup_token(unix_now()).unwrap().unwrap();
        operator
            .set_up(&token, "correct horse battery", "https://hennery.example", unix_now())
            .unwrap();
        let gateway_store = Arc::new(GatewayStore::open(&db).unwrap());
        let gateway = GatewayState {
            runtime: Arc::new(hennery_gateway::runtime::Runtime::new(
                gateway_store.clone(),
                Arc::new(ProxyStore::open(&db).unwrap()),
                Arc::new(MasterKey::from_bytes([7; 32])),
                hennery_kernel::egress::Egress::new(hennery_kernel::egress::Timeouts::DEFAULT).unwrap(),
                Arc::new(hennery_gateway::notify::Silent),
            )),
            operator,
        };
        let app = AppState::new(
            Store::open(&db).unwrap(),
            Hosts::open(&db).unwrap(),
            Operator::open(&db).unwrap(),
        );
        app.store.set_session_mcp(Arc::new(GatewayMcp::for_collector(&gateway)));
        let mut receivers = Vec::new();
        for host in ["host", "host2"] {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let r = app
                .hub
                .register(
                    host,
                    tx,
                    Capabilities(vec![Capability::McpServers, Capability::Steering]),
                    AgentIsolation([("claude".into(), McpIsolation::ClaudeStrict)].into()),
                )
                .unwrap();
            app.hub.mark_ready(host, r.conn_id);
            receivers.push(rx);
        }
        Self {
            _dir: dir,
            app,
            gateway,
            hat,
            other: other.id,
            _receivers: receivers,
        }
    }
    fn start(&self, id: &str, host: &str, hat: &str, active: bool) -> String {
        let mcp = self
            .app
            .store
            .create_session_with_mcp(
                id,
                host,
                "claude",
                "/project",
                hat,
                None,
                McpContext {
                    capable: true,
                    isolation: McpIsolation::ClaudeStrict,
                    rules_name_other_hats: false,
                    source_policy: false,
                    native_sources: false,
                },
            )
            .unwrap()
            .unwrap();
        let token = mcp
            .servers
            .iter()
            .find_map(|s| match s {
                McpServer::Http { name, headers, .. } if name == "hennery_schedule" => {
                    Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
                }
                _ => None,
            })
            .unwrap();
        if active {
            let mut started = SessionBody::session_started("start", format!("agent-{id}"));
            if let SessionBody::SessionStarted { indexed, .. } = &mut started {
                indexed.steering_supported = true;
            }
            self.app.store.ingest(id, 1, &started).unwrap();
        }
        token
    }
    async fn rpc(&self, token: &str, method: &str, params: Value) -> (StatusCode, Value) {
        let response = hennery_sessions::builtin::router(self.app.clone(), self.gateway.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp/builtin/schedule")
                    .header("content-type", "application/json")
                    .header("accept", "application/json")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(
                        json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 512 * 1024).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }
    async fn tool(&self, token: &str, name: &str, args: Value) -> Value {
        let (status, body) = self
            .rpc(token, "tools/call", json!({"name":name,"arguments":args}))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["result"].clone()
    }
}

fn texts(result: &Value) -> Vec<String> {
    let turns = result["structuredContent"]["scheduled_turns"].as_array().unwrap();
    turns
        .iter()
        .map(|turn| turn["prompt"].as_str().unwrap().into())
        .collect()
}
fn code(result: &Value) -> &str {
    assert_eq!(result["isError"], true, "{result}");
    result["structuredContent"]["code"].as_str().unwrap()
}

#[tokio::test]
async fn tools_follow_the_hats_switch() {
    let w = World::new();
    let token = w.start("mine", "host", &w.hat, true);
    let foreign = w.start("other", "host2", &w.other, true);
    let ask = json!({"prompt":"Check the PR","in_minutes":15});
    let (_, list) = w.rpc(&token, "tools/list", json!({})).await;
    assert_eq!(list["result"]["tools"], json!([]));
    assert_eq!(
        code(&w.tool(&token, "session_schedule_turn", ask.clone()).await),
        "scheduling_disabled"
    );
    w.app.store.hat_scheduled_turns(&w.hat, Some(true)).unwrap();
    let (_, list) = w.rpc(&token, "tools/list", json!({})).await;
    let names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "session_schedule_turn",
            "session_scheduled_turns",
            "session_cancel_scheduled_turn"
        ]
    );
    assert_eq!(
        texts(&w.tool(&token, "session_schedule_turn", ask.clone()).await),
        ["Check the PR"]
    );
    assert_eq!(
        code(&w.tool(&foreign, "session_schedule_turn", ask).await),
        "scheduling_disabled",
        "another hat"
    );
    w.app.store.hat_scheduled_turns(&w.hat, Some(false)).unwrap();
    assert_eq!(
        code(&w.tool(&token, "session_scheduled_turns", json!({})).await),
        "scheduling_disabled"
    );
}

#[tokio::test]
async fn a_session_schedules_lists_and_cancels_its_own() {
    let w = World::new();
    let token = w.start("mine", "host", &w.hat, true);
    let neighbour = w.start("neighbour", "host", &w.hat, true);
    w.app.store.hat_scheduled_turns(&w.hat, Some(true)).unwrap();
    let before = unix_now();
    let one = w
        .tool(
            &token,
            "session_schedule_turn",
            json!({"prompt":"soon","in_minutes":15}),
        )
        .await;
    let at = w.app.store.scheduled_turns("mine").unwrap()[0].at / 1000;
    assert!((before + 900..=unix_now() + 900).contains(&at));
    let tomorrow = time::OffsetDateTime::from_unix_timestamp(before + 86400)
        .unwrap()
        .to_offset(time::UtcOffset::from_hms(2, 0, 0).unwrap())
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    w.tool(
        &token,
        "session_schedule_turn",
        json!({"prompt":"tomorrow","at":tomorrow}),
    )
    .await;
    assert_eq!(
        w.app.store.scheduled_turns("mine").unwrap()[1].at / 1000,
        before + 86400
    );
    let list = w.tool(&token, "session_scheduled_turns", json!({})).await;
    assert_eq!(texts(&list), ["soon", "tomorrow"]);
    assert!(list["structuredContent"]["now"].is_string());

    assert_eq!(
        texts(&w.tool(&neighbour, "session_scheduled_turns", json!({})).await).len(),
        0
    );
    let id = one["structuredContent"]["scheduled_turns"][0]["id"].clone();
    let cancel = json!({ "id": id });
    assert_eq!(
        code(
            &w.tool(&neighbour, "session_cancel_scheduled_turn", cancel.clone())
                .await
        ),
        "scheduled_turn_gone"
    );
    let left = w.tool(&token, "session_cancel_scheduled_turn", cancel).await;
    assert_eq!(texts(&left), ["tomorrow"]);
}

#[tokio::test]
async fn wrong_arguments_are_refused_with_a_reason() {
    let w = World::new();
    let token = w.start("mine", "host", &w.hat, true);
    w.app.store.hat_scheduled_turns(&w.hat, Some(true)).unwrap();
    for (args, expected) in [
        (json!({"prompt":"x"}), "schedule_time_format"),
        (json!({"prompt":"x","at":"18:45"}), "schedule_time_format"),
        (json!({"prompt":"x","at":"2027-01-15T18:45:00"}), "schedule_time_format"),
        (
            json!({"prompt":"x","in_minutes":5,"at":"2099-01-01T00:00:00Z"}),
            "schedule_time_format",
        ),
        (json!({"prompt":"x","at":"2020-01-01T00:00:00Z"}), "schedule_time"),
        (json!({"prompt":"x","in_minutes":0}), "schedule_time"),
        (json!({"prompt":"x","in_minutes":i64::MAX}), "schedule_time"),
        (json!({"prompt":" ","in_minutes":5}), "empty_prompt"),
        (
            json!({"prompt":"x","in_minutes":5,"session_id":"other"}),
            "invalid_arguments",
        ),
    ] {
        let refused = w.tool(&token, "session_schedule_turn", args.clone()).await;
        assert_eq!(code(&refused), expected, "{args}");
        assert_ne!(refused["structuredContent"]["message"], "");
    }
    assert!(w.app.store.scheduled_turns("mine").unwrap().is_empty());
}
