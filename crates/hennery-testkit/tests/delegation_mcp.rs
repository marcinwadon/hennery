use axum::Router;
use hennery_gateway::api::GatewayState;
use hennery_gateway::key::MasterKey;
use hennery_gateway::scope::ProxyStore;
use hennery_gateway::session::GatewayMcp;
use hennery_gateway::store::GatewayStore;
use hennery_kernel::hosts::{Enrollment, Hosts};
use hennery_kernel::operator::{Operator, SetupOutcome};
use hennery_kernel::secret::unix_now;
use hennery_proto::frames::{AgentIsolation, Capabilities, Capability, McpIsolation, McpServer};
use hennery_sessions::{
    AppState,
    store::{McpContext, Store},
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
const ORIGIN: &str = "https://hennery.example";

#[tokio::test]
async fn invalid_answer_content_is_an_actionable_tool_result_for_the_parent() {
    let h = Harness::new().await;
    h.state
        .store
        .ingest(
            "session",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "agent"),
        )
        .unwrap();
    let response = h.rpc(json!({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"session_answer","arguments":{"operation_key":"retryable","child_id":"child","pending_id":"question","action":"accept","content":"not JSON"}}})).await;
    assert!(
        response.get("error").is_none(),
        "tool failure must be delivered as an MCP result"
    );
    assert_eq!(response["id"], 21);
    let result = &response["result"];
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["code"], "invalid_arguments");
    assert!(
        result["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("content must be a JSON object")
    );
    assert_eq!(
        serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
        result["structuredContent"]
    );
}

#[tokio::test]
async fn answer_objects_and_encoded_objects_share_strict_validation_and_retry_receipts() {
    use hennery_proto::frames::{Indexed, PendingExtract, PendingKind, SessionBody};
    let h = Harness::new().await;
    h.state
        .store
        .ingest("session", 1, &SessionBody::session_started("r", "parent"))
        .unwrap();
    h.state
        .store
        .create_session_with_mcp(
            "child",
            "host",
            "claude",
            "/project",
            &h.hat,
            None,
            McpContext {
                source_policy: false,
                native_sources: false,
                capable: true,
                isolation: McpIsolation::ClaudeStrict,
                rules_name_other_hats: false,
            },
        )
        .unwrap()
        .unwrap();
    let identity = h.gateway.runtime.store.authenticate_session(&h.token).unwrap().unwrap();
    let mut conn = hennery_kernel::db::open(&h._dir.path().join("hennery.db")).unwrap();
    let tx = conn.transaction().unwrap();
    assert!(h.state.store.bind_family_in(&tx, &identity, 1, "child", 0).unwrap());
    tx.commit().unwrap();
    h.state
        .store
        .ingest("child", 1, &SessionBody::session_started("r", "child"))
        .unwrap();
    let schema = json!({"type":"object","properties":{"color":{"type":"string","enum":["blue","green"]}},"required":["color"],"additionalProperties":false});
    h.state
        .store
        .ingest(
            "child",
            2,
            &SessionBody::PendingOpened {
                pending_id: "question".into(),
                indexed: Indexed {
                    pending: Some(Box::new(PendingExtract {
                        id: "question".into(),
                        kind: PendingKind::Elicitation,
                        option_ids: None,
                        title: None,
                    })),
                    ..Default::default()
                },
                payload: json!({"mode":"form","message":"Choose","requestedSchema":schema}),
            },
        )
        .unwrap();
    let call = |content: Value, child: &str| json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"session_answer","arguments":{"operation_key":"answer","child_id":child,"pending_id":"question","action":"accept","content":content}}});
    for object in [
        json!({"color":"red"}),
        json!({"color":true}),
        json!({}),
        json!({"color":"blue","extra":true}),
    ] {
        for content in [object.clone(), json!(object.to_string())] {
            let response = h.rpc(call(content, "child")).await;
            let result = &response["result"];
            assert_eq!(result["isError"], true);
            assert_eq!(result["structuredContent"]["code"], "invalid_arguments");
            assert!(
                result["structuredContent"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(&schema.to_string())
            );
            assert_eq!(
                serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
                result["structuredContent"]
            );
        }
    }
    let foreign = h.rpc(call(json!({"color":"red"}), "foreign")).await;
    assert_eq!(foreign["result"]["structuredContent"]["code"], "not_found");
    assert!(
        !foreign.to_string().contains("additionalProperties"),
        "do not expose another child's schema"
    );
    let object = json!({"color":"blue"});
    let accepted = h.rpc(call(object.clone(), "child")).await;
    assert_eq!(accepted["result"]["isError"], false, "{accepted}");
    let retry = h.rpc(call(json!(object.to_string()), "child")).await;
    assert_eq!(accepted, retry, "the normalized object has the same durable receipt");
    assert_eq!(
        h.state.store.open_pending("child").unwrap()[0].payload["requestedSchema"],
        schema
    );
}

#[tokio::test]
async fn pinned_codex_tool_metadata_does_not_change_caller_authority() {
    let h = Harness::new().await;
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"session_spawn","arguments":{},"_meta":{"progressToken":1,"callId":"call",
            "threadId":"thread","itemId":"item","x-codex-turn-metadata":{"turn_id":"turn"}}}});
    let actual = h.rpc(call.clone()).await;
    assert_eq!(actual["result"]["structuredContent"]["code"], "session_starting");
    h.state
        .store
        .ingest(
            "session",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "agent"),
        )
        .unwrap();
    let actual = h.rpc(call.clone()).await;
    assert_eq!(actual["result"]["structuredContent"]["code"], "invalid_arguments");
    for meta in [json!([]), json!(null), json!("x"), json!({"large":"x".repeat(16*1024)})] {
        let mut wrong = call.clone();
        wrong["params"]["_meta"] = meta;
        let response = h.post(serde_json::to_vec(&wrong).unwrap()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.json::<Value>().await.unwrap()["error"]["code"], -32602);
    }
    // Keys decode exactly once, including escapes, and duplicate keys remain
    // refused by the transport before metadata can reach a handler.
    let bytes = serde_json::to_string(&call).unwrap();
    let escaped = bytes.replace("\"_meta\"", "\"\\u005fmeta\"");
    assert_eq!(h.post(escaped).await.status(), StatusCode::OK);
    let duplicate = bytes.replace("\"_meta\":", "\"_meta\":{},\"\\u005fmeta\":");
    assert_eq!(h.post(duplicate).await.status(), StatusCode::BAD_REQUEST);
    let wrong_case = bytes.replace("\"_meta\"", "\"_META\"");
    assert_eq!(h.post(wrong_case).await.status(), StatusCode::BAD_REQUEST);
    let mut forged = call;
    forged["params"]["caller"] = "other".into();
    assert_eq!(
        h.post(serde_json::to_vec(&forged).unwrap()).await.status(),
        StatusCode::BAD_REQUEST
    );
}
struct Harness {
    _dir: tempfile::TempDir,
    state: AppState,
    gateway: GatewayState,
    task: tokio::task::JoinHandle<()>,
    url: String,
    token: String,
    hat: String,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Harness {
    async fn new() -> Self {
        Self::with_limits(Default::default()).await
    }
    async fn with_limits(limits: hennery_gateway::proxy::Limits) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let hosts = Hosts::open(&db).unwrap();
        hosts
            .register(
                "host",
                &Enrollment {
                    public_key: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".into(),
                    name: "test".into(),
                    host_version: "0".into(),
                    platform: "linux".into(),
                },
                1,
            )
            .unwrap();
        let hat = hosts.host("host").unwrap().unwrap().default_hat_id;
        let operator = Operator::open(&db).unwrap();
        let setup = operator.issue_setup_token(unix_now()).unwrap().unwrap();
        assert!(matches!(
            operator
                .set_up(&setup, "correct horse battery", ORIGIN, unix_now())
                .unwrap(),
            SetupOutcome::Done { .. }
        ));
        hosts
            .record_hello("host", "0", &Capabilities(vec![Capability::McpServers]), unix_now())
            .unwrap();
        hosts
            .record_mcp_isolation(
                "host",
                &AgentIsolation([("claude".into(), McpIsolation::ClaudeStrict)].into_iter().collect()),
            )
            .unwrap();
        let mut state = AppState::new(Store::open(&db).unwrap(), hosts, operator);
        let gateway_store = Arc::new(GatewayStore::open(&db).unwrap());
        let runtime = Arc::new(hennery_gateway::runtime::Runtime::new(
            gateway_store.clone(),
            Arc::new(ProxyStore::open(&db).unwrap()),
            Arc::new(MasterKey::from_bytes([7; 32])),
            hennery_kernel::egress::Egress::new(hennery_kernel::egress::Timeouts::DEFAULT).unwrap(),
            Arc::new(hennery_gateway::notify::Silent),
        ));
        let gateway = GatewayState {
            runtime,
            operator: state.operator.clone(),
        };
        state.work_observer = Some(gateway.runtime.clone());
        state
            .store
            .set_session_mcp(Arc::new(GatewayMcp::for_collector(&gateway)));
        gateway_store.set_session_tools(&hat, true).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let registered = state
            .hub
            .register(
                "host",
                tx,
                Capabilities(vec![Capability::McpServers]),
                AgentIsolation([("claude".into(), McpIsolation::ClaudeStrict)].into_iter().collect()),
            )
            .unwrap();
        state.hub.mark_ready("host", registered.conn_id);
        let given = state
            .store
            .create_session_with_mcp(
                "session",
                "host",
                "claude",
                "/project",
                &hat,
                None,
                McpContext {
                    source_policy: false,
                    native_sources: false,
                    capable: true,
                    isolation: McpIsolation::ClaudeStrict,
                    rules_name_other_hats: false,
                },
            )
            .unwrap()
            .unwrap();
        let McpServer::Http { headers, .. } = &given.servers[0] else {
            panic!()
        };
        let token = headers[0].value.strip_prefix("Bearer ").unwrap().into();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp/builtin/hennery", listener.local_addr().unwrap());
        let proxy = hennery_gateway::proxy::ProxyState::for_sessions(gateway.runtime.clone(), Default::default());
        let app: Router = hennery_sessions::router(state.clone())
            .merge(hennery_sessions::builtin::router_with_limits(
                state.clone(),
                gateway.clone(),
                limits,
            ))
            .merge(hennery_gateway::proxy::router(proxy));
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            _dir: dir,
            state,
            gateway,
            task,
            url,
            token,
            hat,
        }
    }
    async fn post(&self, body: impl Into<Vec<u8>>) -> reqwest::Response {
        Client::new()
            .post(&self.url)
            .bearer_auth(&self.token)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.into())
            .send()
            .await
            .unwrap()
    }
    async fn rpc(&self, message: Value) -> Value {
        let response = self.post(serde_json::to_vec(&message).unwrap()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert!(!response.headers().contains_key("mcp-session-id"));
        assert!(!response.headers().contains_key("access-control-allow-origin"));
        response.json().await.unwrap()
    }
}
#[tokio::test]
async fn starting_discovery_stateless_protocol_and_native_control_tools() {
    let h = Harness::new().await;
    for version in ["2025-03-26", "2025-06-18", "2025-11-25"] {
        let response = h.rpc(json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"fixture", "version":"1"}}})).await;
        assert_eq!(response["result"]["protocolVersion"], version);
        assert_eq!(response["result"]["capabilities"], json!({"tools":{}}));
        let instructions = response["result"]["instructions"].as_str().unwrap();
        for route in ["session_spawn", "session_create", "hennery_peers"] {
            assert!(instructions.contains(route), "{route}");
        }
    }
    let initialized = h
        .post(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_vec())
        .await;
    assert_eq!(initialized.status(), StatusCode::ACCEPTED);
    assert!(initialized.bytes().await.unwrap().is_empty());
    let discovery = h.rpc(json!({"jsonrpc":"2.0","id":"list","method":"tools/list"})).await;
    let names: std::collections::BTreeSet<_> = discovery["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "session_capabilities",
            "session_create",
            "session_create_status",
            "session_spawn",
            "session_send",
            "session_status",
            "session_list",
            "session_close",
            "session_archive",
            "session_answer"
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(
        h.rpc(json!({"jsonrpc":"2.0","id":2,"method":"ping"})).await["result"],
        json!({})
    );
    let call = h
        .rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call", "params":{"name":"session_spawn","arguments":{}}}))
        .await;
    assert_eq!(call["result"]["isError"], true);
    assert_eq!(call["result"]["structuredContent"]["code"], "session_starting");
    h.state
        .store
        .ingest(
            "session",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "agent"),
        )
        .unwrap();
    let call = h
        .rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call", "params":{"name":"session_spawn","arguments":{}}}))
        .await;
    assert_eq!(call["result"]["structuredContent"]["code"], "invalid_arguments");
    assert_eq!(
        serde_json::from_str::<Value>(call["result"]["content"][0]["text"].as_str().unwrap()).unwrap(),
        call["result"]["structuredContent"]
    );
    for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
        assert_eq!(
            Client::new()
                .request(method, &h.url)
                .bearer_auth(&h.token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
}
#[tokio::test]
async fn authority_and_origin_are_header_only_and_uniformly_refused() {
    let h = Harness::new().await;
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    for auth in [
        None,
        Some("Bearer bad"),
        Some("Bearer hnry_client_bad"),
        Some("Basic xxx"),
    ] {
        let mut req = Client::new()
            .post(&h.url)
            .header("content-type", "application/json")
            .body(body);
        if let Some(auth) = auth {
            req = req.header("authorization", auth);
        }
        assert_eq!(req.send().await.unwrap().status(), StatusCode::NOT_FOUND);
    }
    let repeated = Client::new()
        .post(&h.url)
        .header("authorization", format!("Bearer {}", h.token))
        .header("authorization", format!("Bearer {}", h.token))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(repeated.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        Client::new()
            .post(&h.url)
            .header("cookie", format!("__Host-hennery_session={}", h.token))
            .body(body)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    for origin in [
        "https://foreign.example",
        "null",
        "https://hennery.example/path",
        "garbage",
    ] {
        assert_eq!(
            Client::new()
                .post(&h.url)
                .bearer_auth(&h.token)
                .header("origin", origin)
                .body(body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        Client::new()
            .post(&h.url)
            .bearer_auth(&h.token)
            .header("origin", ORIGIN)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        Client::new()
            .post(format!("{}?caller=session", h.url))
            .bearer_auth(&h.token)
            .body(body)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let response = h.post(body.as_bytes().to_vec()).await.text().await.unwrap();
    assert!(!response.contains(&h.token));
    h.gateway.runtime.store.set_session_tools(&h.hat, false).unwrap();
    assert_eq!(h.post(body.as_bytes().to_vec()).await.status(), StatusCode::NOT_FOUND);
    h.gateway.runtime.store.set_session_tools(&h.hat, true).unwrap();
    assert_eq!(h.post(body.as_bytes().to_vec()).await.status(), StatusCode::NOT_FOUND);
}
#[tokio::test]
async fn strict_dispatch_has_deterministic_differential_refusals_and_positive_escapes() {
    let h = Harness::new().await;
    for body in [
        r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/call"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","\u006dethod":"tools/call"}"#,
        r#"{"jsonrpc":"2.0","id":1,"Method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"session_spawn","arguments":{"owner_id":"foreign"},"caller":"spoof"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"session_spawn","arguments":[]}}"#,
        r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
        "\u{feff}{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}",
    ] {
        let response = h.post(body.as_bytes().to_vec()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        let answer: Value = response.json().await.unwrap();
        assert!(answer["error"]["code"].as_i64().is_some());
    }
    assert_eq!(h.post(vec![0xff, 0xfe]).await.status(), StatusCode::BAD_REQUEST);
    for body in [
        r#"{ "jsonrpc" : "2.0", "id" : 1, "\u006dethod" : "ping" }"#,
        "\r\n\t{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\t",
    ] {
        assert_eq!(h.post(body.as_bytes().to_vec()).await.status(), StatusCode::OK);
    }
    assert_eq!(
        Client::new()
            .post(&h.url)
            .bearer_auth(&h.token)
            .header("mcp-protocol-version", "unknown")
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let unknown = h.rpc(json!({"jsonrpc":"2.0","id":1,"method":"resources/list"})).await;
    assert_eq!(unknown["error"]["code"], -32601);
    assert_eq!(
        Client::new()
            .get(h.url.replace("/mcp/builtin/hennery", "/mcp/builtin/other"))
            .bearer_auth(&h.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn race_disable_or_revoke_cuts_body_read_and_keeps_external_identity() {
    for revoke in [false, true] {
        let h = Harness::new().await;
        let (send, receive) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(2);
        send.send(Ok(axum::body::Bytes::from_static(b"{"))).await.unwrap();
        let stream = futures::stream::unfold(receive, |mut receive| async move {
            receive.recv().await.map(|chunk| (chunk, receive))
        });
        let client = Client::new();
        let request = client
            .post(&h.url)
            .bearer_auth(&h.token)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(reqwest::Body::wrap_stream(stream))
            .send();
        tokio::pin!(request);
        let wait = async {
            while h.gateway.runtime.revocations.watched() == 0 {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! { result = &mut request => panic!("request ended before cut: {result:?}"), result = tokio::time::timeout(std::time::Duration::from_secs(5), wait) => result.unwrap() }
        if revoke {
            use hennery_gateway::session::SessionMcp;
            let mcp = GatewayMcp::for_collector(&h.gateway);
            let mut conn = hennery_kernel::db::open(&h._dir.path().join("hennery.db")).unwrap();
            let tx = conn.transaction().unwrap();
            let cut = mcp.revoke_in(&tx, "session").unwrap();
            tx.commit().unwrap();
            mcp.cut(cut);
        } else {
            h.gateway.runtime.store.set_session_tools(&h.hat, false).unwrap();
        }
        drop(send);
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!response.text().await.unwrap().contains(&h.token));
        assert_eq!(
            h.gateway
                .runtime
                .store
                .authenticate_session(&h.token)
                .unwrap()
                .is_some(),
            !revoke
        );
    }
}

#[tokio::test]
async fn response_ids_are_redacted_after_assembly() {
    let h = Harness::new().await;
    h.state
        .store
        .ingest(
            "session",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "agent"),
        )
        .unwrap();
    let id = h.token.clone();
    let result = h.rpc(json!({"jsonrpc":"2.0","id":id,"method":"ping"})).await;
    assert!(!result.to_string().contains(&h.token));
}

#[tokio::test]
async fn repeated_origin_null_notification_and_nested_duplicates_are_refused() {
    let h = Harness::new().await;
    let response = Client::new()
        .post(&h.url)
        .bearer_auth(&h.token)
        .header("origin", ORIGIN)
        .header("origin", ORIGIN)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    for raw in [
        r#"{"jsonrpc":"2.0","id":null,"method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"x","arguments":{"x":1,"\u0078":2}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":[],"clientInfo":{"name":"x","version":"1"}}}"#,
    ] {
        assert_eq!(
            h.post(raw.as_bytes().to_vec()).await.status(),
            StatusCode::BAD_REQUEST,
            "{raw}"
        );
    }
}

#[tokio::test]
async fn policy_management_requires_browser_auth_origin_and_fresh_step_up() {
    let h = Harness::new().await;
    let endpoint = h
        .url
        .replace("/mcp/builtin/hennery", &format!("/api/hats/{}/session-tools", h.hat));
    let phc = h
        .state
        .operator
        .verify_password("correct horse battery")
        .unwrap()
        .unwrap();
    let fresh = h
        .state
        .operator
        .open_session("test", &phc, unix_now())
        .unwrap()
        .unwrap();
    let stale = h
        .state
        .operator
        .open_session("test", &phc, unix_now() - 600)
        .unwrap()
        .unwrap();
    let client = Client::new();
    for (session, origin, status) in [
        (Some(stale.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
        (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (Some(fresh.as_str()), None, StatusCode::FORBIDDEN),
        (
            Some(fresh.as_str()),
            Some("https://foreign.example"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let mut request = client.patch(&endpoint).json(&json!({"delegation_enabled":false}));
        if let Some(session) = session {
            request = request.header("cookie", format!("__Host-hennery_session={session}"));
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        assert_eq!(request.send().await.unwrap().status(), status);
    }
    let get = client
        .get(&endpoint)
        .header("cookie", format!("__Host-hennery_session={stale}"))
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(
        get.json::<Value>().await.unwrap(),
        json!({"delegation_enabled":true,"revision":1})
    );
    for body in [
        r#"{"delegation_enabled":false,"delegation_enabled":true}"#,
        r#"{"delegation_enabled":false,"owner_id":"foreign"}"#,
    ] {
        assert!(
            !client
                .patch(&endpoint)
                .header("cookie", format!("__Host-hennery_session={fresh}"))
                .header("origin", ORIGIN)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
    }
    let changed = client
        .patch(&endpoint)
        .header("cookie", format!("__Host-hennery_session={fresh}"))
        .header("origin", ORIGIN)
        .json(&json!({"delegation_enabled":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status(), StatusCode::OK);
    assert_eq!(
        changed.json::<Value>().await.unwrap(),
        json!({"delegation_enabled":false,"revision":2})
    );
    assert_eq!(
        h.post(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#.to_vec())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn body_caps_deadlines_content_types_and_request_permits_are_bounded() {
    use hennery_gateway::proxy::Limits;
    use std::time::Duration;
    let h = Harness::with_limits(Limits::new(64, 32, Duration::from_secs(1), Duration::from_millis(50))).await;
    assert_eq!(
        h.post(vec![b' '; hennery_gateway::proxy::MAX_REQUEST_BODY + 1])
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let (send, receive) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(1);
    let stream = futures::stream::unfold(receive, |mut receive| async move {
        receive.recv().await.map(|v| (v, receive))
    });
    let stalled = Client::new()
        .post(&h.url)
        .bearer_auth(&h.token)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(reqwest::Body::wrap_stream(stream))
        .send();
    tokio::pin!(stalled);
    let response = tokio::time::timeout(Duration::from_secs(2), &mut stalled)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
    drop(send);
    for (content, accept, status) in [
        ("text/plain", "application/json", StatusCode::UNSUPPORTED_MEDIA_TYPE),
        ("application/json", "text/event-stream", StatusCode::NOT_ACCEPTABLE),
    ] {
        assert_eq!(
            Client::new()
                .post(&h.url)
                .bearer_auth(&h.token)
                .header("content-type", content)
                .header("accept", accept)
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }
    let busy = Harness::with_limits(Limits::new(0, 32, Duration::from_secs(1), Duration::from_secs(1))).await;
    assert_eq!(
        busy.post(b"{}".to_vec()).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        h.post(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#.to_vec())
            .await
            .status(),
        StatusCode::OK
    );
}

#[path = "../../hennery-gateway/tests/support/differential.rs"]
mod differential;
#[tokio::test]
async fn differential_decoders_cannot_change_the_builtin_dispatch() {
    use differential::{DECODERS, Node};
    let h = Harness::new().await;
    for (raw, accepted) in [
        (r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#, true),
        (r#"{ "jsonrpc" : "2.0", "id":1, "\u006dethod" : "ping" }"#, true),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/list"}"#,
            false,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","Method":"tools/list"}"#,
            false,
        ),
        (r#"{"jsonrpc":"2.0","id":1,"METHOD":"ping"}"#, false),
        (r#"{"jsonrpc":"2.0","id":1,"me_thod":"ping"}"#, false),
        (r#"{"jsonrpc":"2.0","id":1,"method\u0000x":"ping"}"#, false),
    ] {
        let tree: Node = serde_json::from_slice(raw.as_bytes()).unwrap();
        let decoded: Vec<_> = DECODERS.iter().map(|d| d.str(d.get(&tree, "method"))).collect();
        let response = h.post(raw.as_bytes().to_vec()).await;
        if accepted {
            assert!(
                decoded.iter().all(|m| m.as_deref() == Some("ping")),
                "{raw}: {decoded:?}"
            );
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.json::<Value>().await.unwrap()["result"], json!({}));
        } else {
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{raw}: {decoded:?}");
        }
    }
}

#[tokio::test]
async fn exact_builtin_route_preserves_external_builtin_slug_and_rejects_deeper_paths() {
    let h = Harness::new().await;
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}/mcp", upstream.local_addr().unwrap());
    let app = Router::new().route(
        "/mcp",
        axum::routing::post(|| async { axum::Json(json!({"jsonrpc":"2.0","id":1,"result":{"external":true}})) }),
    );
    let upstream_task = tokio::spawn(async move { axum::serve(upstream, app).await.unwrap() });
    let new = hennery_gateway::model::NewConnection {
        slug: "builtin".into(),
        label: "external".into(),
        url: upstream_url,
        hat_id: h.hat.clone(),
        cred_kind: hennery_gateway::model::CredKind::None,
        static_header: None,
        static_prefix: None,
        tool_allowlist: None,
        internal_network: true,
    };
    let hennery_gateway::model::Change::Done(connection) = h.gateway.runtime.store.create(&new, unix_now()).unwrap()
    else {
        panic!()
    };
    h.gateway
        .runtime
        .store
        .replace_mounts(&connection.id, &["host".into()])
        .unwrap();
    let external = h.url.replace("/mcp/builtin/hennery", "/mcp/builtin");
    for disabled in [false, true] {
        if disabled {
            h.gateway.runtime.store.set_session_tools(&h.hat, false).unwrap();
        }
        let response = Client::new()
            .post(&external)
            .bearer_auth(&h.token)
            .header("content-type", "application/json")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap()["result"]["external"], true);
        assert_eq!(
            h.post(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#.to_vec())
                .await
                .status(),
            if disabled {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            }
        );
    }
    for path in ["/mcp/builtin/hennery/other", "/mcp/builtin/other", "/mcp/other/deeper"] {
        assert_eq!(
            Client::new()
                .post(h.url.replace("/mcp/builtin/hennery", path))
                .bearer_auth(&h.token)
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    upstream_task.abort();
}

#[tokio::test]
async fn current_host_capability_and_isolation_are_rechecked_after_reconnect() {
    let h = Harness::new().await;
    for (capable, isolation, status) in [
        (false, McpIsolation::ClaudeStrict, StatusCode::NOT_FOUND),
        (true, McpIsolation::None, StatusCode::NOT_FOUND),
        (true, McpIsolation::ClaudeStrict, StatusCode::OK),
    ] {
        if let Some(connection) = h.state.hub.routable_conn("host") {
            h.state.hub.unregister("host", connection);
        }
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let registration = h
            .state
            .hub
            .register(
                "host",
                tx,
                Capabilities(if capable { vec![Capability::McpServers] } else { vec![] }),
                AgentIsolation([("claude".into(), isolation)].into_iter().collect()),
            )
            .unwrap();
        h.state.hub.mark_ready("host", registration.conn_id);
        assert_eq!(
            h.post(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#.to_vec())
                .await
                .status(),
            status
        );
    }
}

#[tokio::test]
async fn every_protocol_error_verdict_is_positive_and_never_echoes_the_token() {
    let h = Harness::new().await;
    for (raw, code, status) in [
        ("not-json", -32700, StatusCode::BAD_REQUEST),
        (r#"[]"#, -32600, StatusCode::BAD_REQUEST),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"x","arguments":[]}}"#,
            -32602,
            StatusCode::BAD_REQUEST,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#,
            -32601,
            StatusCode::OK,
        ),
    ] {
        let response = h.post(raw.as_bytes().to_vec()).await;
        assert_eq!(response.status(), status);
        assert_eq!(response.json::<Value>().await.unwrap()["error"]["code"], code);
    }
    let answer = h
        .rpc(json!({"jsonrpc":"2.0","id":h.token,"method":"resources/list"}))
        .await;
    assert!(!answer.to_string().contains(&h.token));
}

#[tokio::test]
async fn capability_guard_is_independent_of_isolation_when_old_delivery_was_unisolated() {
    let h = Harness::new().await;
    let conn = hennery_kernel::db::open(&h._dir.path().join("hennery.db")).unwrap();
    conn.execute(
        "UPDATE sessions SET mcp_delivery_mode = 'unisolated' WHERE id = 'session'",
        [],
    )
    .unwrap();
    if let Some(id) = h.state.hub.routable_conn("host") {
        h.state.hub.unregister("host", id);
    }
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let reg = h
        .state
        .hub
        .register("host", tx, Capabilities(vec![]), AgentIsolation::default())
        .unwrap();
    h.state.hub.mark_ready("host", reg.conn_id);
    assert_eq!(
        h.post(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#.to_vec())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn pinned_claude_implementation_metadata_uses_standard_optional_fields() {
    let h = Harness::new().await;
    let result=h.rpc(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"claude-code","title":"Claude Code","version":"fixture","description":"Pinned SDK metadata","websiteUrl":"https://example.com"}}})).await;
    assert_eq!(result["result"]["protocolVersion"], "2025-11-25");
}

#[tokio::test]
async fn origin_scope_and_stateless_method_refusals_precede_the_busy_limit() {
    use std::time::Duration;
    let h = Harness::with_limits(hennery_gateway::proxy::Limits::new(
        0,
        32,
        Duration::from_secs(1),
        Duration::from_secs(1),
    ))
    .await;
    assert_eq!(
        Client::new()
            .post(&h.url)
            .header("origin", "https://foreign.example")
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        Client::new().post(&h.url).body("{}").send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        Client::new()
            .get(&h.url)
            .bearer_auth(&h.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(h.post(b"{}".to_vec()).await.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn positional_json_arrays_cannot_become_messages_or_typed_parameter_objects() {
    let h = Harness::new().await;
    for raw in [
        r#"["2.0",1,"ping",null]"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":["x",{}]}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":["2025-03-26",{},{"name":"x","version":"1"}]}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":["x","1"]}}"#,
    ] {
        assert_eq!(
            h.post(raw.as_bytes().to_vec()).await.status(),
            StatusCode::BAD_REQUEST,
            "{raw}"
        );
    }
}

#[tokio::test]
async fn policy_parse_refusals_do_not_echo_first_party_tokens() {
    let h = Harness::new().await;
    let phc = h
        .state
        .operator
        .verify_password("correct horse battery")
        .unwrap()
        .unwrap();
    let session = h
        .state
        .operator
        .open_session("test", &phc, unix_now())
        .unwrap()
        .unwrap();
    let endpoint = h
        .url
        .replace("/mcp/builtin/hennery", &format!("/api/hats/{}/session-tools", h.hat));
    let raw = format!("{{\"{}\":true}}", h.token);
    let response = Client::new()
        .patch(endpoint)
        .header("cookie", format!("__Host-hennery_session={session}"))
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(raw)
        .send()
        .await
        .unwrap();
    assert!(!response.status().is_success());
    assert!(!response.text().await.unwrap().contains(&h.token));
}
#[tokio::test]
async fn standard_client_icons_are_typed_data_and_positional_icons_are_refused() {
    let h = Harness::new().await;
    for theme in ["light", "dark"] {
        let response=h.rpc(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1","icons":[{"src":"https://example.com/icon.png","mimeType":"image/png","sizes":["16x16"],"theme":theme}]}}})).await;
        assert!(response.get("result").is_some());
    }
    let bad = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1","icons":[["https://example.com/icon.png"]]}}});
    assert_eq!(
        h.post(serde_json::to_vec(&bad).unwrap()).await.status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn tool_deadline_bounds_an_unanswered_host_probe_and_reclaims_request_permit() {
    use hennery_proto::frames::CollectorFrame;
    use std::time::Duration;
    let h = Harness::with_limits(
        hennery_gateway::proxy::Limits::new(1, 32, Duration::from_secs(1), Duration::from_millis(50))
            .with_answer_timeout(Duration::from_millis(50)),
    )
    .await;
    let capabilities = Capabilities(vec![Capability::McpServers, Capability::ResolvePath]);
    h.state
        .hosts
        .record_hello("host", "fixture", &capabilities, unix_now())
        .unwrap();
    let previous = h.state.hub.routable_conn("host").unwrap();
    h.state.hub.unregister("host", previous);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let registered = h
        .state
        .hub
        .register(
            "host",
            tx,
            capabilities,
            AgentIsolation([("claude".into(), McpIsolation::ClaudeStrict)].into_iter().collect()),
        )
        .unwrap();
    h.state.hub.mark_ready("host", registered.conn_id);
    h.state
        .store
        .ingest(
            "session",
            1,
            &hennery_proto::frames::SessionBody::session_started("start", "adapter"),
        )
        .unwrap();
    let (probe,call)=tokio::join!(
        tokio::time::timeout(Duration::from_secs(2),rx.recv()),
        tokio::time::timeout(Duration::from_secs(2),h.rpc(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"session_capabilities","arguments":{}}})))
    );
    assert!(matches!(probe.unwrap().unwrap(), CollectorFrame::ResolvePath { .. }));
    let call = call.expect("tool deadline must bound a stalled host probe");
    assert_eq!(call["result"]["isError"], true);
    assert_eq!(call["result"]["structuredContent"]["code"], "request_timeout");
    let ping = h.rpc(json!({"jsonrpc":"2.0","id":2,"method":"ping"})).await;
    assert_eq!(ping["result"], json!({}));
}

#[tokio::test]
async fn native_work_capture_uses_delivered_project_and_current_operator_turn() {
    let h = Harness::new().await;
    let db = h._dir.path().join("hennery.db");
    let conn = hennery_kernel::db::open(&db).unwrap();
    conn.execute(
        "INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency)
        VALUES(?1,?2,'alpha','host','claude','/project',1,1)",
        [h.state.store.owner_id(), &h.hat],
    )
    .unwrap();
    let attach = |id: &str, path: &str| {
        h.state
            .store
            .create_session_with_mcp(
                id,
                "host",
                "claude",
                path,
                &h.hat,
                None,
                McpContext {
                    source_policy: false,
                    native_sources: false,
                    capable: true,
                    isolation: McpIsolation::ClaudeStrict,
                    rules_name_other_hats: false,
                },
            )
            .unwrap()
            .unwrap()
            .servers
    };
    let bootstrap = |id| {
        attach(id, "/unrelated")
            .into_iter()
            .find_map(|s| match s {
                McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                    Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
                }
                _ => None,
            })
            .expect("ordinary sessions can configure a hat outside runner directories")
    };
    let bootstrap_token = bootstrap("unrelated");
    let neighbor = bootstrap("neighbor");
    let servers = attach("intake", "/project");
    let (url, token) = servers
        .into_iter()
        .find_map(|s| match s {
            McpServer::Http { name, url, headers } if name == "hennery_work" => {
                Some((url, headers[0].value.strip_prefix("Bearer ").unwrap().to_owned()))
            }
            _ => None,
        })
        .expect("matching runner should deliver native Work");
    assert!(url.ends_with("/mcp/builtin/work"));
    let endpoint = h.url.replace("/mcp/builtin/hennery", "/mcp/builtin/work");
    let rpc = |token: String, message: Value| {
        let endpoint = endpoint.clone();
        async move {
            Client::new()
                .post(endpoint)
                .bearer_auth(token)
                .header("accept", "application/json, text/event-stream")
                .json(&message)
                .send()
                .await
                .unwrap()
        }
    };
    let discover = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    for ordinary in [h.token.clone(), bootstrap_token.clone()] {
        let response = rpc(ordinary, discover.clone()).await.json::<Value>().await.unwrap();
        let mut names: Vec<_> = response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "work_answer",
                "work_capture",
                "work_config_propose",
                "work_config_read",
                "work_config_status",
                "work_decision_projects",
                "work_get_question",
                "work_import",
                "work_list_attempts",
                "work_list_tickets",
                "work_run_ticket"
            ]
        );
    }
    h.state
        .store
        .ingest(
            "unrelated",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "unrelated"),
        )
        .unwrap();
    let read =
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"work_config_read","arguments":{}}});
    let settings = rpc(bootstrap_token.clone(), read).await.json::<Value>().await.unwrap();
    assert_eq!(settings["result"]["isError"], false, "{settings}");
    assert_eq!(settings["result"]["structuredContent"]["hat_id"], h.hat);
    assert_eq!(settings["result"]["structuredContent"]["runner"], Value::Null);
    assert!(
        h.state
            .store
            .open_turn(
                "unrelated",
                "setup-turn",
                &[json!({"type":"text","text":"Enable a runner here and capture my launch checklist."})]
            )
            .unwrap()
    );
    let capture_checklist = json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"work_capture","arguments":{"request_key":"setup-checklist","title":"Launch checklist"}}});
    let propose = json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"work_config_propose","arguments":{"request_key":"enable-runner","project":"launch","kind":"runner","config":{"host_id":"host","agent":"claude","cwd":"/unrelated","enabled":true,"concurrency":1,"revision":0}}}});
    let proposed = rpc(bootstrap_token.clone(), propose)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(proposed["result"]["isError"], false, "{proposed}");
    assert_ne!(
        rpc(bootstrap_token.clone(), capture_checklist.clone()).await.status(),
        StatusCode::OK
    );
    let id = proposed["result"]["structuredContent"]["id"].as_str().unwrap();
    let status = json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"work_config_status","arguments":{"proposal_id":id}}});
    let pending = rpc(bootstrap_token.clone(), status.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    let details = &pending["result"]["structuredContent"];
    assert_eq!(pending["result"]["isError"], false, "{pending}");
    assert_eq!(details["id"], id);
    assert_eq!(details["status"], "pending");
    assert_eq!(details["project"], "launch");
    assert_eq!(details["kind"], "runner");
    assert!(details["created_at"].is_i64());
    assert_eq!(details.as_object().unwrap().len(), 5);
    h.state
        .store
        .ingest(
            "neighbor",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "neighbor"),
        )
        .unwrap();
    let other = rpc(neighbor.clone(), status.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(other["result"]["structuredContent"]["code"], "not_found");
    assert!(other["result"]["structuredContent"].get("id").is_none());
    let password = h
        .state
        .operator
        .verify_password("correct horse battery")
        .unwrap()
        .unwrap();
    let fresh = h
        .state
        .operator
        .open_session("test", &password, unix_now())
        .unwrap()
        .unwrap();
    let accept = h.url.replace(
        "/mcp/builtin/hennery",
        &format!("/api/sessions/unrelated/work-config-proposals/{id}/accept"),
    );
    let accepted = Client::new()
        .post(accept)
        .header("cookie", format!("__Host-hennery_session={fresh}"))
        .header("origin", ORIGIN)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), StatusCode::OK, "{}", accepted.text().await.unwrap());
    let captured = rpc(bootstrap_token.clone(), capture_checklist.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(captured["result"]["isError"], false, "{captured}");
    assert_eq!(captured["result"]["structuredContent"]["project"], "launch");
    assert_ne!(rpc(neighbor, capture_checklist.clone()).await.status(), StatusCode::OK);
    use hennery_proto::frames::{SessionBody, TurnOutcome};
    for (n, fact) in [
        SessionBody::TurnStarted {
            turn_id: "setup-turn".into(),
            request_id: "setup-turn".into(),
        },
        SessionBody::TurnEnded {
            turn_id: "setup-turn".into(),
            outcome: TurnOutcome::Failed,
            error: None,
            usage: None,
            stop_reason: None,
        },
    ]
    .iter()
    .enumerate()
    {
        h.state.store.ingest("unrelated", n as u64 + 2, fact).unwrap();
    }
    let decided = rpc(bootstrap_token.clone(), status)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(decided["result"]["isError"], false, "{decided}");
    assert_eq!(decided["result"]["structuredContent"]["status"], "accepted");
    conn.execute(
        "UPDATE work_runners SET enabled=0 WHERE owner_id=?1 AND hat_id=?2 AND project='launch'",
        [h.state.store.owner_id(), &h.hat],
    )
    .unwrap();
    assert_ne!(rpc(bootstrap_token, capture_checklist).await.status(), StatusCode::OK);
    let list = rpc(token.clone(), discover).await.json::<Value>().await.unwrap();
    assert!(
        list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "work_capture")
    );
    h.state
        .store
        .ingest(
            "intake",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "intake"),
        )
        .unwrap();
    let capture = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"work_capture","arguments":{"request_key":"capture-1","title":"Prepare the report"}}});
    let before = rpc(token.clone(), capture.clone()).await.json::<Value>().await.unwrap();
    assert_eq!(before["result"]["structuredContent"]["code"], "operator_required");
    assert!(
        h.state
            .store
            .open_turn(
                "intake",
                "turn1",
                &[json!({"type":"text","text":"Prepare the report from https://example.test/reports/1 and https://example.test/reports/2"})]
            )
            .unwrap()
    );
    conn.execute(
        "INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency,revision)
        VALUES(?1,?2,'manual','host','claude','/manual',0,1,2)",
        [h.state.store.owner_id(), &h.hat],
    )
    .unwrap();
    let manual_token = attach("manual-intake", "/manual")
        .into_iter()
        .find_map(|s| match s {
            McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
            }
            _ => None,
        })
        .expect("manual intake should have Work configuration tools");
    h.state
        .store
        .ingest(
            "manual-intake",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "manual-intake"),
        )
        .unwrap();
    assert_eq!(
        rpc(manual_token.clone(), capture.clone()).await.status(),
        StatusCode::NOT_FOUND
    );
    let manual = json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{
        "name":"work_capture","arguments":{"project":"manual","expected_runner_revision":2,
        "request_key":"manual-1","title":"Review the local report","criteria":[{"text":"Confirm the report is complete"}]}
    }});
    let before_operator = rpc(manual_token.clone(), manual.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        before_operator["result"]["structuredContent"]["code"],
        "operator_required"
    );
    assert!(
        h.state
            .store
            .open_turn(
                "manual-intake",
                "manual-turn",
                &[json!({"type":"text","text":"Capture the local report as paused."})],
            )
            .unwrap()
    );
    let mut invalid = manual.clone();
    invalid["params"]["arguments"]["title"] = json!("");
    let response = rpc(manual_token.clone(), invalid).await.json::<Value>().await.unwrap();
    assert_eq!(response["result"]["structuredContent"]["code"], "invalid_ticket");
    let mut stale = manual.clone();
    stale["params"]["arguments"]["expected_runner_revision"] = json!(1);
    let response = rpc(manual_token.clone(), stale).await.json::<Value>().await.unwrap();
    assert_eq!(response["result"]["structuredContent"]["code"], "work_runner_revision");
    let wrong_root = rpc(token.clone(), manual.clone()).await;
    let wrong_root = wrong_root.json::<Value>().await.unwrap();
    assert_eq!(wrong_root["result"]["structuredContent"]["code"], "not_found");
    let saved = rpc(manual_token.clone(), manual.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(saved["result"]["isError"], false, "{saved}");
    let manual_ticket = &saved["result"]["structuredContent"];
    assert_eq!(manual_ticket["project"], "manual");
    assert_eq!(manual_ticket["status"], "paused");
    assert_eq!(
        h.state
            .store
            .get_ticket(&h.hat, manual_ticket["id"].as_str().unwrap())
            .unwrap()
            .status,
        "paused"
    );
    let mut conflicting = manual.clone();
    conflicting["params"]["arguments"]["title"] = json!("A different report");
    let response = rpc(manual_token.clone(), conflicting)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["code"],
        "ticket_request_conflict"
    );
    let replay = rpc(manual_token.clone(), manual).await.json::<Value>().await.unwrap();
    assert_eq!(replay["result"]["structuredContent"], *manual_ticket);
    let (tickets, attempts): (i64, i64) = conn
        .query_row(
            "SELECT count(*), (SELECT count(*) FROM work_attempts a JOIN work_tickets t
        ON t.owner_id=a.owner_id AND t.id=a.ticket_id WHERE t.hat_id=?2 AND t.project='manual')
        FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND project='manual'",
            [h.state.store.owner_id(), &h.hat],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((tickets, attempts), (1, 0));

    let first = rpc(token.clone(), capture.clone()).await.json::<Value>().await.unwrap();
    assert_eq!(first["result"]["isError"], false, "{first}");
    let ticket = &first["result"]["structuredContent"];
    assert_eq!(ticket["project"], "alpha");
    let ticket_url = reqwest::Url::parse(ticket["ticket_url"].as_str().unwrap()).unwrap();
    assert_eq!(ticket_url.origin().ascii_serialization(), ORIGIN);
    assert_eq!(ticket_url.path(), "/work");
    let mut query = ticket_url.query_pairs();
    let (key, value) = query.next().unwrap();
    assert_eq!(key, "hat");
    assert_eq!(value, h.hat);
    let (key, value) = query.next().unwrap();
    assert_eq!(key, "ticket");
    assert_eq!(value, ticket["id"].as_str().unwrap());
    assert_eq!(
        ticket["original_request"],
        "Prepare the report from https://example.test/reports/1 and https://example.test/reports/2"
    );
    let from_url = json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"work_capture","arguments":{"request_key":"import-1","title":"Review the referenced report","source_url":"https://example.test/reports/1","related_urls":["https://example.test/reports/2"]}}});
    let imported = rpc(token.clone(), from_url.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(imported["result"]["isError"], false, "{imported}");
    let from_source = &imported["result"]["structuredContent"];
    assert_eq!(from_source["source"]["url"], "https://example.test/reports/1");
    let links: i64 = conn
        .query_row(
            "SELECT count(*) FROM native_work_links WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3",
            [h.state.store.owner_id(), &h.hat, from_source["id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(links, 2);
    assert_eq!(from_source["original_request"], ticket["original_request"]);
    assert!(from_source["description"].as_str().unwrap().contains("verify"));
    let again = rpc(token.clone(), from_url).await.json::<Value>().await.unwrap();
    assert_eq!(again["result"]["structuredContent"], *from_source);

    let replay = rpc(token.clone(), capture).await.json::<Value>().await.unwrap();
    assert_eq!(replay["result"]["structuredContent"], *ticket);
    // A genuine attached project session may capture an operator's request,
    // but that alone does not grant it write access to the captured ticket.
    let report = |version: &Value| json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"work_report","arguments":{"outcome":"checkpoint","note":"Persisted a draft","request_key":"progress-1","expected_version":version}}});
    let stranger = rpc(token.clone(), report(&ticket["version"]))
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        stranger["result"]["structuredContent"]["code"],
        "work_assignment_changed"
    );
    let id = ticket["id"].as_str().unwrap();
    let to_working =
        serde_json::from_value(json!({"request_key":"assign","expected_version":ticket["version"],"status":"working"}))
            .unwrap();
    let working = h
        .state
        .store
        .update_ticket(&h.hat, id, "controller", &to_working)
        .unwrap();
    conn.execute("INSERT INTO work_attempts(owner_id,ticket_id,generation,session_id,host_id,agent,cwd,phase,budget) VALUES(?1,?2,1,'intake','host','claude','/project','running',1)",[h.state.store.owner_id(),id]).unwrap();
    let applied = rpc(token.clone(), report(&json!(working.version)))
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(applied["result"]["isError"], false, "{applied}");
    // Linking an object another active ticket owns tells the session that its
    // assignment is suspended, instead of leaving it to be closed mid-turn.
    let link = json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"work_link_source","arguments":{"url":"https://example.test/reports/1","request_key":"link-owned","expected_version":applied["result"]["structuredContent"]["version"]}}});
    let linked = rpc(token.clone(), link).await.json::<Value>().await.unwrap();
    assert_eq!(linked["result"]["isError"], false, "{linked}");
    let linked = &linked["result"]["structuredContent"];
    assert_eq!(linked["assignment_current"], false, "{linked}");
    assert!(
        linked["external_steward"]
            .as_str()
            .unwrap()
            .contains(from_source["id"].as_str().unwrap())
    );
    let reopen = Store::open(&db).unwrap();
    let saved = reopen.get_ticket(&h.hat, id).unwrap();
    assert_eq!(saved.next_action, "Persisted a draft");
    let pause = serde_json::from_value(
        json!({"request_key":"operator-pause","expected_version":saved.version,"status":"paused"}),
    )
    .unwrap();
    let paused = reopen.update_ticket(&h.hat, id, "operator", &pause).unwrap();
    let mut stale = report(&json!(paused.version));
    stale["params"]["arguments"]["request_key"] = json!("after-pause");
    let denied = rpc(token, stale).await.json::<Value>().await.unwrap();
    assert_eq!(denied["result"]["structuredContent"]["code"], "work_assignment_changed");
    let finisher = attach("finisher", "/project")
        .into_iter()
        .find_map(|server| match server {
            McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
            }
            _ => None,
        })
        .unwrap();
    h.state
        .store
        .ingest(
            "finisher",
            1,
            &hennery_proto::frames::SessionBody::session_started("r", "finisher"),
        )
        .unwrap();
    let source_id = from_source["id"].as_str().unwrap();
    let to_working = serde_json::from_value(
        json!({"request_key":"assign-source","expected_version":from_source["version"],"status":"working"}),
    )
    .unwrap();
    let working = h
        .state
        .store
        .update_ticket(&h.hat, source_id, "controller", &to_working)
        .unwrap();
    conn.execute("INSERT INTO work_attempts(owner_id,ticket_id,generation,session_id,host_id,agent,cwd,phase,budget) VALUES(?1,?2,1,'finisher','host','claude','/project','running',1)",[h.state.store.owner_id(),source_id]).unwrap();
    let checkpoint = json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"work_report","arguments":{
        "request_key":"checkout-checkpoint","outcome":"checkpoint","note":"Saved isolated checkout and branch.",
        "expected_version":working.version,"description":"Replacement scope","criteria":[{"text":"Replace criteria"}]
    }}});
    let recorded = rpc(finisher.clone(), checkpoint.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(recorded["result"]["isError"], false, "{recorded}");
    let result = &recorded["result"]["structuredContent"];
    assert_eq!(result["preserved_scope_fields"], json!(["description", "criteria"]));
    assert_eq!(result["description"], working.description);
    assert_eq!(result["criteria"], json!(working.criteria));
    let replayed = rpc(finisher.clone(), checkpoint).await.json::<Value>().await.unwrap();
    assert_eq!(&replayed["result"]["structuredContent"], result);
    let working = h.state.store.get_ticket(&h.hat, source_id).unwrap();
    assert_eq!(working.next_action, "Saved isolated checkout and branch.");
    let criteria=working.criteria.iter().map(|criterion|json!({"text":criterion.text,"evidence":"Verified the final report against both referenced documents."})).collect::<Vec<_>>();
    let done = json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"work_report","arguments":{"request_key":"verified-result","outcome":"done","note":"Delivered the verified result","result":"Report summary: both references agree.","criteria":criteria,"expected_version":working.version}}});
    let closed = rpc(finisher.clone(), done.clone()).await.json::<Value>().await.unwrap();
    assert_eq!(closed["result"]["isError"], false, "{closed}");
    let replayed = rpc(finisher, done).await.json::<Value>().await.unwrap();
    assert_eq!(
        closed["result"]["structuredContent"],
        replayed["result"]["structuredContent"]
    );
    h.state
        .store
        .ingest(
            "finisher",
            2,
            &hennery_proto::frames::SessionBody::SessionParked {
                reason: hennery_proto::frames::ParkReason::Idle,
            },
        )
        .unwrap();
    hennery_sessions::work_runner::start(&h.state);
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let phase: String = conn
                .query_row("SELECT phase FROM work_attempts WHERE session_id='finisher'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            if phase == "stopped" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    h.state.shutdown.cancel();
    let persisted = reopen.get_ticket(&h.hat, source_id).unwrap();
    assert_eq!(persisted.status, "done");
    assert_eq!(persisted.result, "Report summary: both references agree.");
    assert!(persisted.history.iter().any(|entry| entry.actor == "session:finisher"));
    let attempts: i64 = conn
        .query_row(
            "SELECT count(*) FROM work_attempts WHERE ticket_id=?1",
            [source_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attempts, 1);
}

#[tokio::test]
async fn native_work_imports_and_verifies_a_local_backlog() {
    let h = Harness::new().await;
    let conn = hennery_kernel::db::open(&h._dir.path().join("hennery.db")).unwrap();
    let owner = h.state.store.owner_id();
    let local = h._dir.path().join("local-project");
    let other = h._dir.path().join("other-project");
    std::fs::create_dir(&local).unwrap();
    std::fs::create_dir(&other).unwrap();
    let local = local.to_str().unwrap();
    let other = other.to_str().unwrap();
    for (project, cwd) in [("local", local), ("other", other)] {
        conn.execute(
            "INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency,revision)
             VALUES(?1,?2,?3,'host','claude',?4,0,1,2)",
            rusqlite::params![owner, h.hat, project, cwd],
        )
        .unwrap();
    }
    let attach = |id: &str, cwd: &str, hat: &str| {
        let session = h
            .state
            .store
            .create_session_with_mcp(
                id,
                "host",
                "claude",
                cwd,
                hat,
                None,
                McpContext {
                    source_policy: false,
                    native_sources: false,
                    capable: true,
                    isolation: McpIsolation::ClaudeStrict,
                    rules_name_other_hats: false,
                },
            )
            .unwrap()
            .unwrap();
        h.state
            .store
            .ingest(id, 1, &hennery_proto::frames::SessionBody::session_started("r", id))
            .unwrap();
        session
            .servers
            .into_iter()
            .find_map(|s| match s {
                McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                    Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
                }
                _ => None,
            })
            .unwrap()
    };
    let token = attach("importer", local, &h.hat);
    let sibling = attach("replay", local, &h.hat);
    let wrong = attach("other-intake", other, &h.hat);
    let endpoint = h.url.replace("/mcp/builtin/hennery", "/mcp/builtin/work");
    let rpc = async |token: &str, name: &str, arguments: Value| {
        Client::new()
            .post(&endpoint)
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["result"]
            .clone()
    };
    let key = |n: usize| {
        if n == 41 {
            "MIX-001".to_owned()
        } else {
            format!("LOCAL-{n:03}")
        }
    };
    let tickets: Vec<Value> = (0..42)
        .map(|n| {
            let mut deps = Vec::new();
            if n > 0 && n != 41 {
                deps.push(json!({"key":key(n-1)}));
            }
            if (2..=10).contains(&n) {
                deps.push(json!({"key":key(n-2)}));
            }
            let criteria: Vec<_> = (0..if n < 35 { 2 } else { 1 })
                .map(|index| json!({"text":format!("Verify item {n} criterion {index}")}))
                .collect();
            json!({"external_key":key(n),"title":format!("Local item {n}"),"description":"Local project fixture",
            "status":"paused","manual_gate":n<9,"criteria":criteria,"dependencies":deps})
        })
        .collect();
    let manifest = json!({"project":"local","expected_runner_revision":2,"request_key":"backlog-1","tickets":tickets});
    assert_eq!(
        rpc(&token, "work_import", manifest.clone()).await["structuredContent"]["code"],
        "operator_required"
    );
    // A connected client supplying the same words through a session
    // cannot exercise the operator's native import path.
    let external = attach("external-intake", local, &h.hat);
    assert!(
        h.state
            .store
            .open_turn(
                "external-intake",
                "external-turn",
                &[json!({"type":"text","text":"Import the approved local backlog as paused."})]
            )
            .unwrap()
    );
    assert_eq!(conn.execute("UPDATE turns SET input_origin=?1 WHERE session_id='external-intake' AND turn_id='external-turn' AND owner_id=?2",
        rusqlite::params![json!({"kind":"external_client","client_id":"fixture","operation_id":"import"}).to_string(),owner]).unwrap(),1);
    assert_eq!(
        rpc(&external, "work_import", manifest.clone()).await["structuredContent"]["code"],
        "operator_required"
    );
    // Simulate the durable delivery facts for a direct turn that an external
    // client subsequently steers. The native MCP binding must confer no write authority.
    conn.execute("UPDATE turns SET input_origin='{\"kind\":\"operator\"}' WHERE session_id='external-intake' AND turn_id='external-turn' AND owner_id=?1",[owner]).unwrap();
    conn.execute("INSERT INTO events(session_id,kind,body,ts,owner_id) VALUES('external-intake','steering_attempt',?1,'2026-01-01T00:00:00Z',?2)",
        rusqlite::params![json!({"turn_id":"external-turn","origin":{"kind":"external_client","client_id":"fixture","operation_id":"steer"}}).to_string(),owner]).unwrap();
    assert_eq!(
        rpc(&external, "work_import", manifest.clone()).await["structuredContent"]["code"],
        "operator_required"
    );
    for id in ["importer", "replay", "other-intake"] {
        assert!(
            h.state
                .store
                .open_turn(
                    id,
                    &format!("{id}-turn"),
                    &[json!({"type":"text","text":"Import the approved local backlog as paused."})]
                )
                .unwrap()
        );
    }
    let mut stale = manifest.clone();
    stale["expected_runner_revision"] = json!(1);
    assert_eq!(
        rpc(&token, "work_import", stale).await["structuredContent"]["code"],
        "work_runner_revision"
    );
    assert_eq!(
        rpc(&wrong, "work_import", manifest.clone()).await["structuredContent"]["code"],
        "not_found"
    );
    assert_eq!(
        rpc(
            &wrong,
            "work_list_tickets",
            json!({"project":"local","expected_runner_revision":2})
        )
        .await["structuredContent"]["code"],
        "not_found"
    );

    for (suffix, entries, error) in [
        ("duplicate", json!([tickets[0], tickets[0]]), "work_import_duplicate"),
        (
            "missing",
            json!([tickets[0], {"external_key":"missing","title":"Missing","dependencies":[{"key":"absent"}]}]),
            "work_import_dependency",
        ),
        (
            "cycle",
            json!([tickets[0], {"external_key":"cycle","title":"Cycle","dependencies":[{"key":"cycle"}]}]),
            "ticket_dependency_cycle",
        ),
    ] {
        let call = json!({"project":"local","expected_runner_revision":2,"request_key":suffix,"tickets":entries});
        assert_eq!(
            rpc(&token, "work_import", call).await["structuredContent"]["code"],
            error
        );
    }
    let counts = || -> (i64, i64, i64, i64) {
        conn.query_row(
            "SELECT (SELECT count(*) FROM work_tickets), (SELECT count(*) FROM work_import_keys),
            (SELECT count(*) FROM work_import_receipts),(SELECT count(*) FROM work_attempts)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    };
    assert_eq!(counts(), (0, 0, 0, 0));
    // Force a late storage error after the first insert. Native intake must
    // roll back both ticket history and all import bookkeeping.
    conn.execute_batch(
        "CREATE TRIGGER reject_test_item BEFORE INSERT ON work_tickets
        WHEN json_extract(NEW.body,'$.title')='Local item 1' BEGIN SELECT RAISE(ABORT,'fixture rejection'); END;",
    )
    .unwrap();
    assert_eq!(rpc(&token, "work_import", manifest.clone()).await["isError"], true);
    assert_eq!(counts(), (0, 0, 0, 0));
    conn.execute_batch("DROP TRIGGER reject_test_item").unwrap();
    let imported = rpc(&token, "work_import", manifest.clone()).await;
    assert_eq!(imported["isError"], false, "{imported}");
    let imported = &imported["structuredContent"];
    assert_eq!(imported["created"], 42);
    let ids = &imported["ticket_ids"];
    let mut reordered = manifest.clone();
    reordered["tickets"].as_array_mut().unwrap().reverse();
    let replay = rpc(&sibling, "work_import", reordered).await;
    assert_eq!(replay["structuredContent"]["ticket_ids"], *ids);
    assert_eq!(replay["structuredContent"]["created"], 0);
    assert_eq!(counts(), (42, 42, 1, 0));
    let mut collision = manifest.clone();
    collision["tickets"][0]["title"] = json!("Conflicting gate");
    assert_eq!(
        rpc(&token, "work_import", collision.clone()).await["structuredContent"]["code"],
        "work_import_conflict"
    );
    collision["request_key"] = json!("backlog-2");
    assert_eq!(
        rpc(&token, "work_import", collision).await["structuredContent"]["code"],
        "work_import_conflict"
    );
    assert_eq!(counts(), (42, 42, 1, 0));

    let mut query = json!({"project":"local","expected_runner_revision":2,"limit":20});
    let mut listed = Vec::new();
    loop {
        let page = rpc(&token, "work_list_tickets", query.clone()).await;
        assert_eq!(page["isError"], false, "{page}");
        let page = &page["structuredContent"];
        assert_eq!(page["total"], 42);
        listed.extend(page["tickets"].as_array().unwrap().iter().cloned());
        if page["next_cursor"].is_null() {
            break;
        }
        query["after"] = page["next_cursor"].clone();
    }
    assert_eq!(listed.len(), 42);
    let unique: std::collections::BTreeSet<_> = listed.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(unique.len(), 42);
    assert_eq!(listed.iter().filter(|t| t["manual_gate"] == true).count(), 9);
    assert_eq!(
        listed
            .iter()
            .map(|t| t["dependencies"].as_array().unwrap().len())
            .sum::<usize>(),
        49
    );
    assert_eq!(
        listed
            .iter()
            .map(|t| t["criterion_count"].as_u64().unwrap())
            .sum::<u64>(),
        77
    );
    assert!(
        listed
            .iter()
            .all(|t| t["attempt_count"] == 0 && t["status"] == "paused")
    );
    assert!(listed.iter().all(|t| t.get("criteria").is_none()));
    let exact = rpc(
        &token,
        "work_list_tickets",
        json!({"project":"local","expected_runner_revision":2,"external_key":"MIX-001"}),
    )
    .await;
    let exact = &exact["structuredContent"];
    assert_eq!(exact["total"], 1);
    assert!(exact["next_cursor"].is_null());
    assert_eq!(exact["tickets"][0]["id"], ids["MIX-001"]);
    assert_eq!(exact["tickets"][0]["criteria"][0]["text"], "Verify item 41 criterion 0");
    let first = ids[key(0)].as_str().unwrap();
    let second = ids[key(1)].as_str().unwrap();
    let attempts = rpc(
        &token,
        "work_list_attempts",
        json!({"project":"local","expected_runner_revision":2,"ticket_id":first}),
    )
    .await;
    assert_eq!(attempts["structuredContent"]["attempts"], json!([]));
    let attempts = rpc(
        &wrong,
        "work_list_attempts",
        json!({"project":"other","expected_runner_revision":2,"ticket_id":first}),
    )
    .await;
    assert_eq!(attempts["structuredContent"]["code"], "not_found");
    let across = json!({"project":"other","expected_runner_revision":2,"request_key":"cross-project",
        "tickets":[{"external_key":"X","title":"Outside","dependencies":[{"id":first}]}]});
    assert_eq!(
        rpc(&wrong, "work_import", across).await["structuredContent"]["code"],
        "work_import_dependency"
    );
    assert_eq!(counts(), (42, 42, 1, 0));

    let browser = Client::new();
    let accept = |ticket| {
        h.url.replace(
            "/mcp/builtin/hennery",
            &format!("/api/hats/{}/work/tickets/{ticket}/go", h.hat),
        )
    };
    let decision = json!({"expected_version":1,"request_key":"go","note":"Reviewed and accepted."});
    let no_access = browser
        .post(accept(first))
        .header("origin", ORIGIN)
        .json(&decision)
        .send()
        .await
        .unwrap();
    assert!(!no_access.status().is_success());
    let password = h
        .state
        .operator
        .verify_password("correct horse battery")
        .unwrap()
        .unwrap();
    let cookie = h
        .state
        .operator
        .open_session("test", &password, unix_now())
        .unwrap()
        .unwrap();
    let approve = async |ticket| {
        browser
            .post(accept(ticket))
            .header("origin", ORIGIN)
            .header("cookie", format!("__Host-hennery_session={cookie}"))
            .json(&decision)
            .send()
            .await
            .unwrap()
    };
    let blocked = approve(second).await;
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
    let generic = browser
        .patch(
            h.url
                .replace("/mcp/builtin/hennery", &format!("/api/hats/{}/tickets/{first}", h.hat)),
        )
        .header("origin", ORIGIN)
        .header("cookie", format!("__Host-hennery_session={cookie}"))
        .json(&json!({"expected_version":1,"request_key":"unsafe-resume","status":"queued","next_action":"Run it"}))
        .send()
        .await
        .unwrap();
    assert_eq!(generic.status(), StatusCode::CONFLICT);
    let go = approve(first).await;
    assert_eq!(go.status(), StatusCode::OK, "{}", go.text().await.unwrap());
    let replay_go = approve(first).await;
    assert_eq!(replay_go.status(), StatusCode::OK);
    let observed = h.state.store.get_ticket(&h.hat, first).unwrap();
    assert_eq!(observed.status, "done");
    assert_eq!(observed.result, "GO\n\nReviewed and accepted.");
    let next = h.state.store.get_ticket(&h.hat, second).unwrap();
    assert!(next.dependency_blockers.is_empty());
    assert_eq!(next.status, "paused");
    assert_eq!(counts(), (42, 42, 1, 0));

    // Existing operator-created dependencies can cross projects within a
    // hat. The project-scoped reader exposes only the blocker count.
    let outside = h
        .state
        .store
        .create_ticket(
            &h.hat,
            "operator",
            &serde_json::from_value(json!({
                "project":"other","request_key":"existing-outside","title":"Existing work","dependencies":[second]
            }))
            .unwrap(),
        )
        .unwrap();
    let outside_list = rpc(
        &wrong,
        "work_list_tickets",
        json!({
            "project":"other","expected_runner_revision":2
        }),
    )
    .await;
    assert_eq!(
        outside_list["structuredContent"]["tickets"][0]["dependencies"],
        json!([])
    );
    assert_eq!(
        outside_list["structuredContent"]["tickets"][0]["blocked_dependency_count"],
        1
    );
    let additional = rpc(
        &wrong,
        "work_import",
        json!({
            "project":"other","expected_runner_revision":2,"request_key":"existing-native-dependency",
            "tickets":[{"external_key":"NEXT","title":"Follow up","dependencies":[{"id":outside.id}]}]
        }),
    )
    .await;
    assert_eq!(additional["structuredContent"]["created"], 1, "{additional}");
    assert_eq!(counts(), (44, 43, 2, 0));

    // The same project key in another hat is a different project.
    use hennery_kernel::hats::{HatChange, NewRule};
    let HatChange::Done(foreign) = h.state.hosts.create_hat("Other test hat", None, unix_now()).unwrap() else {
        panic!("could not create fixture hat");
    };
    h.state
        .hosts
        .replace_path_rules(
            "host",
            &[NewRule {
                prefix: other.into(),
                hat_id: foreign.id.clone(),
                verified: true,
            }],
        )
        .unwrap();
    conn.execute(
        "INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency,revision)
        VALUES(?1,?2,'local','host','claude',?3,0,1,2)",
        rusqlite::params![owner, foreign.id, other],
    )
    .unwrap();
    let foreign_token = attach("foreign-intake", other, &foreign.id);
    let list_args = json!({"project":"local","expected_runner_revision":2,"external_key":"MIX-001"});
    assert_eq!(
        rpc(&foreign_token, "work_list_tickets", list_args).await["structuredContent"]["total"],
        0
    );
    let attempts = rpc(
        &foreign_token,
        "work_list_attempts",
        json!({"project":"local","expected_runner_revision":2,"ticket_id":first}),
    )
    .await;
    assert_eq!(attempts["structuredContent"]["code"], "not_found");
    assert_eq!(counts(), (44, 43, 2, 0));

    // The enabled switch stays off while one explicit manual request enters the
    // existing scheduler. An ordinary queued ticket in the same project waits.
    let queued = h
        .state
        .store
        .create_ticket(
            &h.hat,
            "operator",
            &serde_json::from_value(json!({
                "project":"local","request_key":"ordinary-queued","title":"Wait in the ordinary queue"
            }))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(queued.status, "queued");
    let chosen = ids["MIX-001"].as_str().unwrap();
    let operator = attach("manual-operator", local, &h.hat);
    assert!(
        h.state
            .store
            .open_turn(
                "manual-operator",
                "manual-run-request",
                &[json!({"type":"text","text":"Run only MIX-001 once. Keep automatic start off."})]
            )
            .unwrap()
    );
    let request = |ticket_id: &str, request_key: &str| {
        json!({"project":"local","expected_runner_revision":2,
            "ticket_id":ticket_id,"expected_version":1,"request_key":request_key})
    };
    let run = request(chosen, "run-mix-001");
    let mut wrong_project = run.clone();
    wrong_project["project"] = json!("other");
    assert_eq!(
        rpc(&operator, "work_run_ticket", wrong_project).await["structuredContent"]["code"],
        "not_found"
    );
    let foreign_result = rpc(&foreign_token, "work_run_ticket", run.clone()).await;
    assert_eq!(foreign_result["structuredContent"]["code"], "operator_required");
    assert!(
        h.state
            .store
            .open_turn(
                "foreign-intake",
                "foreign-manual-run",
                &[json!({"type":"text","text":"Run the selected ticket in this project."})]
            )
            .unwrap()
    );
    assert!(matches!(
        rpc(&foreign_token, "work_run_ticket", run.clone()).await["structuredContent"]["code"].as_str(),
        Some("not_found" | "ticket_not_found")
    ));
    let mut stale = run.clone();
    stale["expected_runner_revision"] = json!(1);
    assert_eq!(
        rpc(&operator, "work_run_ticket", stale).await["structuredContent"]["code"],
        "work_runner_revision"
    );
    let mut stale_ticket = run.clone();
    stale_ticket["expected_version"] = json!(2);
    assert_eq!(
        rpc(&operator, "work_run_ticket", stale_ticket).await["structuredContent"]["code"],
        "version_conflict"
    );
    // The same attached token and text have less authority in an external
    // client's turn. Set the origin as a synthetic fixture, then use HTTP MCP.
    conn.execute(
        "UPDATE turns SET input_origin=?1 WHERE owner_id=?2 AND session_id='replay' AND turn_id='replay-turn'",
        rusqlite::params![json!({"kind":"external_client","client_id":"test-client","operation_id":"test-operation","inbox_worker":false}).to_string(), owner],
    )
    .unwrap();
    assert_eq!(
        rpc(&sibling, "work_run_ticket", run.clone()).await["structuredContent"]["code"],
        "operator_required"
    );
    let mut gate_run = request(second, "try-go");
    gate_run["expected_version"] = json!(next.version);
    assert_eq!(
        rpc(&operator, "work_run_ticket", gate_run).await["structuredContent"]["code"],
        "work_manual_gate"
    );
    let blocked_id = ids[key(40)].as_str().unwrap();
    let mut blocked_run = request(blocked_id, "try-blocked");
    blocked_run["expected_version"] = json!(h.state.store.get_ticket(&h.hat, blocked_id).unwrap().version);
    assert_eq!(
        rpc(&operator, "work_run_ticket", blocked_run).await["structuredContent"]["code"],
        "work_manual_prerequisites"
    );
    assert_eq!(counts(), (45, 43, 2, 0));
    let accepted = rpc(&operator, "work_run_ticket", run.clone()).await;
    assert_eq!(accepted["isError"], false, "{accepted}");
    let accepted = &accepted["structuredContent"];
    assert_eq!(accepted["ticket_id"], chosen);
    assert_eq!(accepted["status"], "queued");
    let receipt = rpc(&operator, "work_run_ticket", run.clone()).await;
    assert_eq!(&receipt["structuredContent"], accepted);
    let mut duplicate = request(chosen, "double-tap");
    duplicate["expected_version"] = accepted["version"].clone();
    assert_eq!(
        rpc(&operator, "work_run_ticket", duplicate).await["structuredContent"]["code"],
        "work_manual_pending"
    );
    let mut collision = request(&queued.id, "run-mix-001");
    collision["expected_version"] = json!(queued.version);
    assert_eq!(
        rpc(&operator, "work_run_ticket", collision).await["structuredContent"]["code"],
        "ticket_request_conflict"
    );

    let (sender, _frames) = tokio::sync::mpsc::unbounded_channel();
    let registration = h
        .state
        .hub
        .register(
            "host",
            sender,
            Capabilities(vec![Capability::McpServers, Capability::ResolvePath]),
            AgentIsolation([("claude".into(), McpIsolation::ClaudeStrict)].into()),
        )
        .unwrap();
    hennery_sessions::work_runner::start(&h.state);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(counts(), (45, 43, 2, 0), "reconnecting host is not ready");
    h.state.hub.mark_ready("host", registration.conn_id);
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let got = rpc(
                &token,
                "work_list_attempts",
                json!({"project":"local","ticket_id":chosen,"expected_runner_revision":2}),
            )
            .await;
            assert_eq!(got["isError"], false, "{got}");
            if got["structuredContent"]["total"] == 1 {
                assert_eq!(got["structuredContent"]["attempts"][0]["generation"], 1);
                assert_eq!(got["structuredContent"]["attempts"][0]["manual"], true);
                break;
            }
            assert_eq!(got["structuredContent"]["total"], 0);
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    let receipt = rpc(&operator, "work_run_ticket", run).await;
    assert_eq!(&receipt["structuredContent"], accepted);
    let tickets = rpc(
        &token,
        "work_list_tickets",
        json!({
            "project":"local","expected_runner_revision":2,"limit":50
        }),
    )
    .await;
    let tickets = tickets["structuredContent"]["tickets"].as_array().unwrap();
    assert_eq!(tickets.len(), 43);
    assert!(
        tickets
            .iter()
            .filter(|ticket| ticket["id"] != chosen)
            .all(|ticket| ticket["attempt_count"] == 0)
    );
    assert_eq!(counts(), (45, 43, 2, 1));
    let runner = rpc(&token, "work_config_read", json!({"project":"local"})).await;
    assert_eq!(runner["structuredContent"]["runner"]["enabled"], false);
    assert_eq!(runner["structuredContent"]["runner"]["revision"], 2);
    h.state.shutdown.cancel();
}

#[tokio::test]
async fn operator_can_queue_a_single_manual_run_through_work_rest() {
    let h = Harness::new().await;
    let base = h.url.trim_end_matches("/mcp/builtin/hennery");
    let browser = Client::new();
    let password = h
        .state
        .operator
        .verify_password("correct horse battery")
        .unwrap()
        .unwrap();
    let cookie = h
        .state
        .operator
        .open_session("test", &password, unix_now())
        .unwrap()
        .unwrap();
    let request = |method, path: &str| {
        browser
            .request(method, format!("{base}{path}"))
            .header("origin", ORIGIN)
            .header("cookie", format!("__Host-hennery_session={cookie}"))
    };
    let runner = request(
        reqwest::Method::PUT,
        &format!("/api/hats/{}/work/runner?project=local", h.hat),
    )
    .json(&json!({"host_id":"host","agent":"claude","cwd":"/project","enabled":false,"concurrency":1,"revision":0}))
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(runner["revision"], 1);
    let tickets = format!("/api/hats/{}/tickets", h.hat);
    let ticket = request(reqwest::Method::POST, &tickets)
        .json(&json!({"project":"local","title":"Synthetic ticket","request_key":"create"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = ticket["id"].as_str().unwrap();
    let paused = request(reqwest::Method::PATCH, &format!("{tickets}/{id}"))
        .json(&json!({"expected_version":ticket["version"],"request_key":"pause","status":"paused","next_action":"Review before starting"}))
        .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    let work = format!("/api/hats/{}/work/tickets/{id}", h.hat);
    let run_path = format!("{work}/run");
    let execution = format!("{work}/execution");
    let body =
        json!({"expected_version":paused["version"],"runner_revision":runner["revision"],"request_key":"manual"});
    let unauthenticated = browser
        .post(format!("{base}{run_path}"))
        .header("origin", ORIGIN)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let hennery_kernel::hats::HatChange::Done(other) = h.state.hosts.create_hat("Other", None, unix_now()).unwrap()
    else {
        panic!("failed to create the second hat")
    };
    let wrong_hat = request(
        reqwest::Method::POST,
        &format!("/api/hats/{}/work/tickets/{id}/run", other.id),
    )
    .json(&body)
    .send()
    .await
    .unwrap();
    assert_eq!(wrong_hat.status(), StatusCode::NOT_FOUND);
    let mut stale = body.clone();
    stale["runner_revision"] = json!(2);
    let conflict = request(reqwest::Method::POST, &run_path)
        .json(&stale)
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let read = async || {
        request(reqwest::Method::GET, &execution)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let before = read().await;
    assert_eq!(before["enabled"], false);
    assert_eq!(before["runner_revision"], 1);
    assert!(before["manual_run"].is_null());
    assert!(before["manual_run_blocker"].is_null());
    let run = async || {
        request(reqwest::Method::POST, &run_path)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let queued = run().await;
    assert_eq!(queued["status"], "queued");
    assert_eq!(run().await, queued);
    let after = read().await;
    assert_eq!(after["enabled"], false);
    assert_eq!(after["runner_revision"], 1);
    assert_eq!(after["manual_run"]["state"], "queued");
    assert!(after["manual_run"]["generation"].is_null());
    assert_eq!(after["attempts"], json!([]));
}

#[tokio::test]
async fn native_work_runner_uses_only_operator_approved_and_confirmed_config() {
    assert_work_launch_uses_approved_and_confirmed_config(false).await;
}

#[tokio::test]
async fn native_work_manual_run_uses_confirmed_full_access_with_autostart_off() {
    assert_work_launch_uses_approved_and_confirmed_config(true).await;
}

async fn assert_work_launch_uses_approved_and_confirmed_config(manual: bool) {
    use hennery_proto::{
        delegation_host::{CatalogFreshness, ConfigCompleteness, ConfigEvidence, HostCatalog, SecurityClassification},
        frames::{CollectorFrame, ConfigValue, HostFrame, Indexed, SessionBody, SessionConfig, TurnOutcome},
    };
    let h = Harness::new().await;
    let conn = hennery_kernel::db::open(&h._dir.path().join("hennery.db")).unwrap();
    let (sender, mut frames) = tokio::sync::mpsc::unbounded_channel();
    let capabilities = Capabilities(vec![
        Capability::McpServers,
        Capability::ResolvePath,
        Capability::CatalogProbe,
        Capability::DelegationConfig,
        Capability::OperatorResume,
    ]);
    let isolation = AgentIsolation(
        [
            ("claude".into(), McpIsolation::ClaudeStrict),
            ("codex".into(), McpIsolation::None),
        ]
        .into(),
    );
    h.state
        .hosts
        .record_hello("host", "test", &capabilities, unix_now())
        .unwrap();
    h.state.hosts.record_mcp_isolation("host", &isolation).unwrap();
    let registered = h.state.hub.register("host", sender, capabilities, isolation).unwrap();
    h.state.hub.mark_ready("host", registered.conn_id);
    h.state
        .store
        .ingest("session", 1, &SessionBody::session_started("r", "operator-session"))
        .unwrap();
    assert!(
        h.state
            .store
            .open_turn(
                "session",
                "configure-work",
                &[json!({"type":"text","text":"Propose the project-specific settings for my review."})]
            )
            .unwrap()
    );

    let browser = Client::new();
    let password = h
        .state
        .operator
        .verify_password("correct horse battery")
        .unwrap()
        .unwrap();
    let cookie = h
        .state
        .operator
        .open_session("test", &password, unix_now())
        .unwrap()
        .unwrap();
    let endpoint = h.url.replace("/mcp/builtin/hennery", "/mcp/builtin/work");
    let rpc = async |token: &str, name: &str, args: Value| {
        browser
            .post(&endpoint)
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["result"]
            .clone()
    };
    let mut tickets = Vec::new();
    for (project, mode) in [("explicit", "agent-full-access"), ("unoffered", "unavailable-mode")] {
        let cwd = h._dir.path().join(project);
        std::fs::create_dir(&cwd).unwrap();
        let enabled = !manual || project != "explicit";
        let runtime = json!({"model":"test-model","mode":mode,"effort":{"axis":"reasoning_effort","value":"high"}});
        let proposal = rpc(&h.token,"work_config_propose",json!({
            "project":project,"request_key":project,"kind":"runner",
            "config":{"revision":0,"host_id":"host","cwd":cwd,"agent":"codex","enabled":enabled,"concurrency":1,"session_config":runtime}
        })).await;
        assert_eq!(proposal["isError"], false, "{proposal}");
        let id = proposal["structuredContent"]["id"].as_str().unwrap();
        let settings = rpc(&h.token, "work_config_read", json!({"project":project})).await;
        assert!(settings["structuredContent"]["runner"].is_null());
        let accept = h.url.replace(
            "/mcp/builtin/hennery",
            &format!("/api/sessions/session/work-config-proposals/{id}/accept"),
        );
        assert!(
            !browser
                .post(&accept)
                .header("origin", ORIGIN)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
        let approved = browser
            .post(accept)
            .header("origin", ORIGIN)
            .header("cookie", format!("__Host-hennery_session={cookie}"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(approved.status(), StatusCode::OK, "{}", approved.text().await.unwrap());
        let settings = rpc(&h.token, "work_config_read", json!({"project":project})).await;
        assert_eq!(settings["structuredContent"]["runner"]["session_config"], runtime);
        assert_eq!(settings["structuredContent"]["runner"]["enabled"], enabled);
        tickets.push(cwd);
    }
    let bad = h
        .state
        .store
        .create_ticket(
            &h.hat,
            "operator",
            &serde_json::from_value(json!({
                "project":"unoffered","title":"Unavailable runtime","request_key":"unoffered"
            }))
            .unwrap(),
        )
        .unwrap()
        .id;
    let verifier = h
        .state
        .store
        .create_session_with_mcp(
            "verifier",
            "host",
            "codex",
            tickets[0].to_str().unwrap(),
            &h.hat,
            None,
            McpContext {
                source_policy: false,
                native_sources: false,
                capable: true,
                isolation: McpIsolation::None,
                rules_name_other_hats: false,
            },
        )
        .unwrap()
        .unwrap()
        .servers
        .into_iter()
        .find_map(|s| match s {
            McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
            }
            _ => None,
        })
        .unwrap();
    h.state
        .store
        .ingest("verifier", 1, &SessionBody::session_started("r", "verify-work"))
        .unwrap();
    let historical =
        "Import both tickets paused. Keep them paused until individually selected. Do not write to the provider.";
    assert!(
        h.state
            .store
            .open_turn("verifier", "import-paused", &[json!({"type":"text","text":historical})])
            .unwrap()
    );
    let imported = rpc(
        &verifier,
        "work_import",
        json!({
            "project":"explicit","expected_runner_revision":1,"request_key":"import-paused",
            "tickets":[{"external_key":"SELECTED","title":"Implement the selected local task"},
                       {"external_key":"SIBLING","title":"Keep this sibling paused"}]
        }),
    )
    .await;
    assert_eq!(imported["isError"], false, "{imported}");
    let good = imported["structuredContent"]["ticket_ids"]["SELECTED"]
        .as_str()
        .unwrap();
    let sibling = imported["structuredContent"]["ticket_ids"]["SIBLING"].as_str().unwrap();
    for (offset, body) in [
        SessionBody::TurnStarted {
            turn_id: "import-paused".into(),
            request_id: "import-paused".into(),
        },
        SessionBody::TurnEnded {
            turn_id: "import-paused".into(),
            outcome: TurnOutcome::Failed,
            error: None,
            usage: None,
            stop_reason: None,
        },
    ]
    .iter()
    .enumerate()
    {
        h.state.store.ingest("verifier", offset as u64 + 2, body).unwrap();
    }
    if manual {
        assert!(
            h.state
                .store
                .open_turn(
                    "verifier",
                    "manual-full-access",
                    &[json!({"type":"text","text":"Run the explicit ticket with its approved project settings."})]
                )
                .unwrap()
        );
        let requested = rpc(
            &verifier,
            "work_run_ticket",
            json!({
                "project":"explicit","expected_runner_revision":1,"ticket_id":good,
                "expected_version":1,"request_key":"manual-full-access"
            }),
        )
        .await;
        assert_eq!(requested["isError"], false, "{requested}");
    } else {
        let resume = browser
            .patch(
                h.url
                    .replace("/mcp/builtin/hennery", &format!("/api/hats/{}/tickets/{good}", h.hat)),
            )
            .header("origin", ORIGIN)
            .header("cookie", format!("__Host-hennery_session={cookie}"))
            .json(&json!({"expected_version":1,"request_key":"resume-selected","status":"queued"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resume.status(), StatusCode::OK, "{}", resume.text().await.unwrap());
    }
    let options = vec![
        json!({"type":"select","id":"model","category":"model","currentValue":"other-model","options":[{"value":"test-model"},{"value":"other-model"}]}),
        json!({"type":"select","id":"mode","category":"mode","currentValue":"workspace-write","options":[{"value":"workspace-write"},{"value":"agent-full-access"}]}),
        json!({"type":"select","id":"reasoning_effort","category":"thought_level","currentValue":"low","options":[{"value":"low"},{"value":"high"}]}),
    ];
    let catalog = HostCatalog {
        agent: "codex".into(),
        adapter_revision: "fixture".into(),
        config_options: options.clone(),
        defaults: SessionConfig {
            model: Some("other-model".into()),
            mode: Some("workspace-write".into()),
            axes: [("reasoning_effort".into(), ConfigValue::Id("low".into()))].into(),
            ..Default::default()
        },
        security: SecurityClassification {
            known: true,
            axes: Default::default(),
        },
        freshness: CatalogFreshness::Fresh,
        saved_at: None,
    };
    let reply = |frame| {
        let response = match frame {
            CollectorFrame::ResolvePath { request_id, path } => HostFrame::ResolvedPath {
                request_id,
                canonical: path,
                exists: true,
                is_dir: true,
            },
            CollectorFrame::ProbeCatalog { request_id, .. } => HostFrame::Catalog {
                request_id,
                catalog: catalog.clone(),
            },
            _ => return,
        };
        h.state.hub.probe_reply("host", registered.conn_id, response);
    };
    hennery_sessions::work_runner::start(&h.state);
    let (session, request, generation, config, worker_token) =
        tokio::time::timeout(std::time::Duration::from_secs(12), async {
            loop {
                let frame = frames.recv().await.unwrap();
                if let CollectorFrame::DelegatedAttach {
                    session_id,
                    request_id,
                    config,
                    attach_generation,
                    agent,
                    cwd,
                    operator_initiated,
                    mcp,
                    ..
                } = frame
                {
                    assert!(!operator_initiated, "Work keeps the workspace root fence");
                    assert_eq!(agent, "codex");
                    assert_eq!(cwd, tickets[0].to_str().unwrap(), "Unconfirmed modes must never attach");
                    let worker_token = mcp
                        .mcp_servers
                        .into_iter()
                        .find_map(|server| match server {
                            McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                                Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
                            }
                            _ => None,
                        })
                        .expect("Work is delivered even when automatic start is off");
                    break (session_id, request_id, attach_generation, config, worker_token);
                }
                reply(frame);
            }
        })
        .await
        .unwrap();
    let attempt: String = conn
        .query_row(
            "SELECT ticket_id FROM work_attempts WHERE session_id=?1",
            [&session],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attempt, good);
    assert_eq!(config.model.as_deref(), Some("test-model"));
    assert_eq!(config.mode.as_deref(), Some("agent-full-access"));
    assert_eq!(config.axes["reasoning_effort"], ConfigValue::Id("high".into()));
    let mut lower = config.clone();
    lower.mode = Some("workspace-write".into());
    let proof = |revision, actual| Indexed {
        config_evidence: Some(Box::new(ConfigEvidence {
            attach_generation: generation,
            config_revision: revision,
            completeness: ConfigCompleteness::Complete,
            actual,
        })),
        config_options: Some(options.clone()),
        ..Default::default()
    };
    h.state
        .store
        .ingest(
            &session,
            1,
            &SessionBody::SessionStarted {
                request_id: request,
                agent_session_id: "mock-codex".into(),
                indexed: proof(1, lower),
                agent_home: None,
            },
        )
        .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(650);
    while let Ok(Some(frame)) = tokio::time::timeout_at(deadline, frames.recv()).await {
        assert!(
            !matches!(
                frame,
                CollectorFrame::Prompt { .. }
                    | CollectorFrame::DelegatedPrompt { .. }
                    | CollectorFrame::DelegatedAttach { .. }
            ),
            "The configured ticket must wait for exact proof and the unoffered ticket must never attach"
        );
        reply(frame);
    }
    h.state
        .store
        .ingest(
            &session,
            2,
            &SessionBody::AcpUpdate {
                indexed: proof(2, config),
                payload: json!({"sessionUpdate":"config_option_update"}),
            },
        )
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let frame = frames.recv().await.unwrap();
            if let CollectorFrame::DelegatedPrompt {
                session_id,
                content,
                expected,
                ..
            } = frame
            {
                assert_eq!(session_id, session);
                assert_eq!(expected.attach_generation, generation);
                assert_eq!(expected.config_revision, 2);
                let prompt = content[0]["text"].as_str().unwrap();
                assert!(
                    prompt.contains(&format!("Hennery admitted ticket {good} for attempt generation 1")),
                    "{prompt}"
                );
                assert!(prompt.contains("governs initial admission"), "{prompt}");
                assert!(
                    prompt.contains("across repositories within the ticket scope"),
                    "{prompt}"
                );
                assert!(prompt.contains("Full Access does not grant manual GO"), "{prompt}");
                assert!(prompt.contains("wait_reason"), "{prompt}");
                assert!(
                    !prompt.contains(historical),
                    "The historical batch text stays outside the launch prompt"
                );
                assert!(!prompt.contains(sibling), "No other ticket is admitted");
                break;
            }
            assert!(!matches!(frame, CollectorFrame::DelegatedAttach { .. }));
            reply(frame);
        }
    })
    .await
    .unwrap();
    let execution = async |id| {
        let path = h.url.replace(
            "/mcp/builtin/hennery",
            &format!("/api/hats/{}/work/tickets/{id}/execution", h.hat),
        );
        browser
            .get(path)
            .header("cookie", format!("__Host-hennery_session={cookie}"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let succeeded = execution(good).await;
    assert_eq!(succeeded["attempts"][0]["launch"]["confirmed"], true, "{succeeded}");
    assert_eq!(
        succeeded["attempts"][0]["launch"]["actual"]["mode"],
        "agent-full-access"
    );
    let current = rpc(&worker_token, "work_current", json!({})).await;
    assert_eq!(current["isError"], false, "{current}");
    assert_eq!(current["structuredContent"]["ticket"]["id"], good);
    assert_eq!(current["structuredContent"]["ticket"]["original_request"], historical);
    assert_eq!(
        current["structuredContent"]["admission"],
        json!({
            "ticket_id":good,"generation":1,"kind":if manual {"manual_run"} else {"project_queue"},
            "host_id":"host","agent":"codex","cwd":tickets[0]
        })
    );
    let sibling_attempts = rpc(
        &verifier,
        "work_list_attempts",
        json!({
            "project":"explicit","expected_runner_revision":1,"ticket_id":sibling
        }),
    )
    .await;
    assert_eq!(sibling_attempts["structuredContent"]["total"], 0, "{sibling_attempts}");
    if manual {
        assert_eq!(succeeded["enabled"], false);
        assert_eq!(succeeded["manual_run"]["state"], "running");
    }
    let attempts = rpc(
        &verifier,
        "work_list_attempts",
        json!({
            "project":"explicit","expected_runner_revision":1,"ticket_id":good
        }),
    )
    .await;
    assert_eq!(attempts["structuredContent"]["total"], 1, "{attempts}");
    assert_eq!(attempts["structuredContent"]["attempts"][0]["generation"], 1);
    assert_eq!(attempts["structuredContent"]["attempts"][0]["manual"], manual);
    assert_eq!(
        attempts["structuredContent"]["attempts"][0]["launch"]["confirmed"],
        true
    );
    let rejected = execution(&bad).await;
    assert_eq!(rejected["attempts"][0]["launch"]["confirmed"], false, "{rejected}");
    assert_eq!(
        rejected["attempts"][0]["launch"]["error"], "configuration_unavailable",
        "{rejected}"
    );
    let runtime = &current["structuredContent"]["checkpoints"][0]["runtime"];
    assert_eq!(runtime["confirmed"], true, "{current}");
    assert_eq!(runtime["mode"], "agent-full-access");
    let version = &current["structuredContent"]["ticket"]["version"];
    let head = "a".repeat(40);
    let pr = "https://github.com/fake/widget/pull/42";
    let args = json!({"outcome":"wait","note":"Recheck the failed build before patching.",
        "wait_source":pr,"observed_head":head,"wait_reason":"ci","request_key":"ci-1","expected_version":version});
    let unlinked = rpc(&worker_token, "work_report", args.clone()).await;
    assert_eq!(unlinked["isError"], true, "{unlinked}");
    let (report, reason) = if manual {
        (
            json!({"outcome":"wait","note":"Connection lost before reading the build. Retry the read.",
            "wait_reason":"network","request_key":"retry-1","expected_version":version}),
            "network",
        )
    } else {
        let linked = rpc(
            &worker_token,
            "work_link_source",
            json!({"url":pr,"request_key":"bind-pr","expected_version":version}),
        )
        .await;
        assert_eq!(linked["isError"], false, "{linked}");
        (args, "ci")
    };
    let waiting = rpc(&worker_token, "work_report", report.clone()).await;
    assert_eq!(waiting["isError"], false, "{waiting}");
    assert_eq!(waiting["structuredContent"]["status"], "waiting");
    let feedback = &waiting["structuredContent"]["feedback"];
    assert_eq!(feedback["reason"], reason);
    assert_eq!(feedback["round"], 1);
    assert!(feedback["scheduled_at"].as_i64().unwrap() > unix_now());
    assert_eq!(
        rpc(&worker_token, "work_report", report).await["structuredContent"],
        waiting["structuredContent"]
    );
    let after = execution(good).await;
    assert_eq!(after["attempts"][0]["feedback"], *feedback);
    assert_eq!(after["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(after["enabled"], !manual);
    if !manual {
        assert_eq!(feedback["observed_head"], head);
        assert_eq!(feedback["source"], pr);
    }
    h.state.shutdown.cancel();
}

#[tokio::test]
async fn operator_can_delegate_an_ordinary_question_to_one_native_peer_session() {
    use hennery_proto::{
        delegation_host::{CatalogFreshness, ConfigCompleteness, ConfigEvidence, HostCatalog, SecurityClassification},
        frames::{CollectorFrame, HostFrame, Indexed, ParkReason, SessionBody, SessionConfig},
    };
    use hennery_sessions::store::ResumeRequest;

    let h = Harness::new().await;
    let conn = hennery_kernel::db::open(&h._dir.path().join("hennery.db")).unwrap();
    let owner = h.state.store.owner_id();
    conn.execute(
        "INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency)
         VALUES(?1,?2,'alpha','host','claude','/project',1,1)",
        [owner, &h.hat],
    )
    .unwrap();
    let mcp_context = |isolation| McpContext {
        source_policy: false,
        native_sources: false,
        capable: true,
        isolation,
        rules_name_other_hats: false,
    };
    let work_token = |servers: Vec<McpServer>| {
        servers
            .into_iter()
            .find_map(|s| match s {
                McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                    Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
                }
                _ => None,
            })
            .unwrap()
    };
    let attach = |id: &str, agent: &str, cwd: &str, isolation| {
        let session = h
            .state
            .store
            .create_session_with_mcp(id, "host", agent, cwd, &h.hat, None, mcp_context(isolation))
            .unwrap()
            .unwrap();
        h.state
            .store
            .ingest(id, 1, &SessionBody::session_started("r", id))
            .unwrap();
        work_token(session.servers)
    };
    let worker = attach("worker", "claude", "/project", McpIsolation::ClaudeStrict);
    let peer = attach("peer", "codex", "/other-folder", McpIsolation::None);
    let neighbor = attach("neighbor", "codex", "/other-folder", McpIsolation::None);
    let input =
        serde_json::from_value(json!({"project":"alpha","title":"Synthetic Work","request_key":"create"})).unwrap();
    let ticket = h.state.store.create_ticket(&h.hat, "operator", &input).unwrap();
    let assignment = serde_json::from_value(json!({
        "request_key":"assignment","expected_version":ticket.version,"status":"working"
    }))
    .unwrap();
    let working = h
        .state
        .store
        .update_ticket(&h.hat, &ticket.id, "controller", &assignment)
        .unwrap();
    conn.execute(
        "INSERT INTO work_attempts(owner_id,ticket_id,generation,session_id,host_id,agent,cwd,phase,budget)
          VALUES(?1,?2,1,'worker','host','claude','/project','running',1)",
        [owner, &ticket.id],
    )
    .unwrap();

    let browser = Client::new();
    let endpoint = h.url.replace("/mcp/builtin/hennery", "/mcp/builtin/work");
    let rpc = async |token: &str, body: Value| {
        browser
            .post(&endpoint)
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&body)
            .send()
            .await
            .unwrap()
    };
    let list = async |token: &str| rpc(token, json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).await;
    let decision_tools = async |token: &str| {
        list(token)
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| {
                matches!(
                    tool["name"].as_str(),
                    Some("work_decision_projects" | "work_get_question" | "work_answer")
                )
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let call = async |token: &str, name: &str, arguments: Value| {
        rpc(
            token,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["result"]
            .clone()
    };
    let asked = call(
        &worker,
        "work_report",
        json!({
            "outcome":"ask","note":"Use the compact or wide layout?",
            "request_key":"ordinary-question","expected_version":working.version
        }),
    )
    .await;
    assert_eq!(asked["isError"], false, "{asked}");
    assert_eq!(asked["structuredContent"]["status"], "blocked");
    // An adapter may cache its initial MCP catalog for the lifetime of the attachment.
    let cached = decision_tools(&peer).await;
    assert!(
        decision_tools(&worker).await.is_empty(),
        "worker catalog must stay separate"
    );
    for index in 0..41 {
        let input = serde_json::from_value(json!({
            "project":"alpha","title":format!("Other synthetic ticket {index}"),"request_key":format!("other-{index}")
        }))
        .unwrap();
        let other = h.state.store.create_ticket(&h.hat, "operator", &input).unwrap();
        let pause = serde_json::from_value(json!({
            "request_key":format!("pause-{index}"),"expected_version":other.version,"status":"paused",
            "next_action":"Held for explicit release"
        }))
        .unwrap();
        assert_eq!(
            h.state
                .store
                .update_ticket(&h.hat, &other.id, "operator", &pause)
                .unwrap()
                .status,
            "paused"
        );
    }
    conn.execute(
        "UPDATE work_runners SET enabled=0 WHERE owner_id=?1 AND hat_id=?2 AND project='alpha'",
        [owner, &h.hat],
    )
    .unwrap();

    let password = h
        .state
        .operator
        .verify_password("correct horse battery")
        .unwrap()
        .unwrap();
    let cookie = h
        .state
        .operator
        .open_session("test", &password, unix_now())
        .unwrap()
        .unwrap();
    let consent_url = h.url.replace(
        "/mcp/builtin/hennery",
        &format!("/api/hats/{}/work/decision-peers?project=alpha", h.hat),
    );
    let request = |method| {
        browser
            .request(method, &consent_url)
            .header("origin", ORIGIN)
            .header("cookie", format!("__Host-hennery_session={cookie}"))
    };
    let initial = request(reqwest::Method::GET)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let project = &initial["project_id"];
    let question_input = json!({"project_id":project,"ticket_id":ticket.id});
    assert_eq!(
        call(&peer, "work_get_question", question_input.clone()).await["structuredContent"]["code"],
        "not_found"
    );
    assert!(
        initial["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "peer")
    );
    assert!(
        !initial["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "worker")
    );
    h.state
        .store
        .ingest(
            "peer",
            2,
            &SessionBody::SessionParked {
                reason: ParkReason::Idle,
            },
        )
        .unwrap();
    assert_eq!(list(&peer).await.status(), StatusCode::NOT_FOUND);
    let grant = |prior: Value| {
        json!({"project_id":project,"binding":initial["binding"],
        "session_id":"peer","expected_consent_id":prior,"action":"grant","ttl_seconds":900})
    };
    let consent = async |body: Value| request(reqwest::Method::POST).json(&body).send().await.unwrap();
    let no_cookie = browser
        .post(&consent_url)
        .header("origin", ORIGIN)
        .json(&grant(Value::Null))
        .send()
        .await
        .unwrap();
    assert_eq!(no_cookie.status(), StatusCode::UNAUTHORIZED);

    let first = consent(grant(Value::Null))
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(first["grants"][0]["status"], "active");
    assert!(
        first["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == "peer" && session["lifecycle"] == "parked")
    );
    let first_id = first["grants"][0]["id"].clone();
    assert_eq!(consent(grant(Value::Null)).await.status(), StatusCode::CONFLICT);
    let ResumeRequest::Starting {
        mcp,
        committed_seq,
        agent_session_id,
        ..
    } = h
        .state
        .store
        .request_resume_with_mcp("peer", &h.hat, mcp_context(McpIsolation::None))
        .unwrap()
    else {
        panic!("same granted session should resume");
    };
    let resumed = work_token(mcp.servers);
    assert_ne!(peer, resumed);
    assert_eq!(list(&peer).await.status(), StatusCode::NOT_FOUND);
    // ACP initializes its MCP servers before the resumed operator turn starts.
    let refreshed = decision_tools(&resumed).await;
    assert_eq!(refreshed.len(), 3, "the resumed peer should discover the answer tools");
    assert_eq!(
        cached.len(),
        refreshed.len(),
        "a catalog cached before consent must still work"
    );
    assert_eq!(refreshed, cached);
    h.state
        .store
        .ingest(
            "peer",
            committed_seq + 1,
            &SessionBody::session_started("resume", &agent_session_id),
        )
        .unwrap();
    let peer = resumed;
    assert_eq!(
        call(&neighbor, "work_get_question", question_input.clone()).await["structuredContent"]["code"],
        "not_found"
    );
    assert_eq!(
        call(&peer, "work_get_question", question_input.clone()).await["structuredContent"]["code"],
        "operator_required"
    );
    assert!(
        h.state
            .store
            .open_turn(
                "peer",
                "operator-turn",
                &[json!({"type":"text","text":"Read the layout question and respond compact."})]
            )
            .unwrap()
    );

    // The test injects the durable origin fixture. The MCP request still goes
    // through authentication and the ordinary-question endpoint.
    conn.execute(
        "UPDATE turns SET input_origin=?1 WHERE owner_id=?2 AND session_id='peer' AND turn_id='operator-turn'",
        rusqlite::params![
            json!({"kind":"external_client","client_id":"test-client","operation_id":"test-op"}).to_string(),
            owner
        ],
    )
    .unwrap();
    assert_eq!(
        call(&peer, "work_get_question", question_input.clone()).await["structuredContent"]["code"],
        "operator_required"
    );
    conn.execute("UPDATE turns SET input_origin='{\"kind\":\"operator\"}' WHERE owner_id=?1 AND session_id='peer' AND turn_id='operator-turn'", [owner]).unwrap();
    let inventory = call(&peer, "work_decision_projects", json!({})).await;
    assert_eq!(inventory["structuredContent"]["projects"][0]["consent_id"], first_id);

    conn.execute(
        "UPDATE work_decision_peer_consents SET expires_at=0 WHERE owner_id=?1 AND id=?2",
        [owner, first_id.as_str().unwrap()],
    )
    .unwrap();
    assert_eq!(
        call(&peer, "work_get_question", question_input.clone()).await["structuredContent"]["code"],
        "not_found"
    );
    let rotated = consent(grant(first_id.clone()))
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let consent_id = &rotated["grants"][0]["id"];
    assert_ne!(consent_id, &first_id);
    let read = call(&peer, "work_get_question", question_input.clone()).await;
    assert_eq!(read["isError"], false, "{read}");
    let payload = &read["structuredContent"];
    let question = &payload["question"];
    assert_eq!(payload["consent_id"], *consent_id);
    assert_eq!(question["kind"], "ordinary_work_question");
    assert_eq!(question["text"], "Use the compact or wide layout?");
    let answer = json!({"project_id":project,"consent_id":consent_id,"ticket_id":ticket.id,
        "decision_id":question["decision_id"],"generation":question["generation"],
        "expected_version":question["version"],"request_key":"selected-answer","answer":"Use compact."});
    let mut stale = answer.clone();
    stale["consent_id"] = first_id;
    assert_eq!(
        call(&peer, "work_answer", stale).await["structuredContent"]["code"],
        "not_found"
    );
    let accepted = call(&peer, "work_answer", answer.clone()).await;
    assert_eq!(accepted["isError"], false, "{accepted}");
    assert_eq!(accepted["structuredContent"]["status"], "queued");
    assert_eq!(accepted["structuredContent"]["execution"], "manual_start_required");
    assert_eq!(
        call(&peer, "work_answer", answer.clone()).await["structuredContent"],
        accepted["structuredContent"]
    );

    let revoked = consent(json!({"project_id":project,"binding":initial["binding"],
        "session_id":"peer","expected_consent_id":consent_id,"action":"revoke"}))
    .await
    .error_for_status()
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(revoked["grants"][0]["status"], "revoked");
    assert_eq!(decision_tools(&peer).await, cached);
    assert_ne!(revoked["grants"][0]["id"], *consent_id);
    assert_eq!(
        call(&peer, "work_answer", answer).await["structuredContent"]["code"],
        "not_found"
    );
    assert_eq!(consent(grant(Value::Null)).await.status(), StatusCode::CONFLICT);
    let remaining: (i64, i64, i64) = conn
        .query_row(
            "SELECT count(*),sum(status='paused'),sum(status='queued' AND id=?3) FROM work_tickets
         WHERE owner_id=?1 AND hat_id=?2 AND project='alpha'",
            rusqlite::params![owner, h.hat, ticket.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(remaining, (42, 41, 1));
    let (attempts, enabled): (i64, bool) = conn
        .query_row(
            "SELECT (SELECT count(*) FROM work_attempts WHERE owner_id=r.owner_id),r.enabled
         FROM work_runners r WHERE r.owner_id=?1 AND r.hat_id=?2 AND r.project='alpha'",
            [owner, &h.hat],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((attempts, enabled), (1, false));

    // The operator authorizes only this continuation, with autostart still off.
    h.state.store.ingest("worker", 2, &SessionBody::SessionClosed).unwrap();
    let run = json!({
        "project":"alpha","ticket_id":ticket.id,"expected_version":accepted["structuredContent"]["version"],
        "expected_runner_revision":1,"request_key":"run-answered-ticket"
    });
    let outside_project = call(&peer, "work_run_ticket", run.clone()).await;
    assert_eq!(outside_project["isError"], true, "{outside_project}");

    let operator = attach("run-operator", "claude", "/project", McpIsolation::ClaudeStrict);
    assert!(
        h.state
            .store
            .open_turn(
                "run-operator",
                "run-selected-ticket",
                &[json!({"type":"text","text":"Run only the answered synthetic ticket once. Keep autostart off."})]
            )
            .unwrap()
    );
    let (sender, mut frames) = tokio::sync::mpsc::unbounded_channel();
    let capabilities = Capabilities(vec![
        Capability::McpServers,
        Capability::ResolvePath,
        Capability::CatalogProbe,
        Capability::DelegationConfig,
        Capability::OperatorResume,
    ]);
    let isolation = AgentIsolation([("claude".into(), McpIsolation::ClaudeStrict)].into());
    h.state
        .hosts
        .record_hello("host", "test", &capabilities, unix_now())
        .unwrap();
    h.state.hosts.record_mcp_isolation("host", &isolation).unwrap();
    let registration = h.state.hub.register("host", sender, capabilities, isolation).unwrap();
    h.state.hub.mark_ready("host", registration.conn_id);
    hennery_sessions::work_runner::start(&h.state);
    let list_args = json!({"project":"alpha","ticket_id":ticket.id,"expected_runner_revision":1});
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let attempts = call(&operator, "work_list_attempts", list_args.clone()).await;
            assert_eq!(attempts["isError"], false, "{attempts}");
            assert_eq!(attempts["structuredContent"]["total"], 1);
            if attempts["structuredContent"]["attempts"][0]["phase"] == "stopped" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let started = call(&operator, "work_run_ticket", run.clone()).await;
    assert_eq!(started["isError"], false, "{started}");
    assert_eq!(
        call(&operator, "work_run_ticket", run).await["structuredContent"],
        started["structuredContent"]
    );
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let later: (i64, i64) = conn
                .query_row(
                    "SELECT count(*),sum(ticket_id=?2 AND generation=2) FROM work_attempts WHERE owner_id=?1",
                    [owner, &ticket.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            if later != (1, 0) {
                assert_eq!(later, (2, 1));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let attempts = call(&operator, "work_list_attempts", list_args).await;
    assert_eq!(attempts["isError"], false, "{attempts}");
    assert_eq!(attempts["structuredContent"]["total"], 2);
    assert_eq!(attempts["structuredContent"]["attempts"][0]["generation"], 2);
    assert_eq!(attempts["structuredContent"]["attempts"][0]["manual"], true);
    let resumed = attempts["structuredContent"]["attempts"][0]["session_id"]
        .as_str()
        .unwrap();
    let worker_token = tokio::time::timeout(std::time::Duration::from_secs(12), async {
        let mut token = None;
        loop {
            match frames.recv().await.unwrap() {
                CollectorFrame::ResolvePath { request_id, path } => {
                    h.state.hub.probe_reply(
                        "host",
                        registration.conn_id,
                        HostFrame::ResolvedPath {
                            request_id,
                            canonical: path,
                            exists: true,
                            is_dir: true,
                        },
                    );
                }
                CollectorFrame::ProbeCatalog { request_id, .. } => {
                    h.state.hub.probe_reply(
                        "host",
                        registration.conn_id,
                        HostFrame::Catalog {
                            request_id,
                            catalog: HostCatalog {
                                agent: "claude".into(),
                                adapter_revision: "fixture".into(),
                                config_options: vec![],
                                defaults: SessionConfig::default(),
                                security: SecurityClassification {
                                    known: true,
                                    axes: Default::default(),
                                },
                                freshness: CatalogFreshness::Fresh,
                                saved_at: None,
                            },
                        },
                    );
                }
                CollectorFrame::DelegatedAttach {
                    session_id,
                    request_id,
                    attach_generation,
                    config,
                    mcp,
                    ..
                } => {
                    assert_eq!(session_id, resumed);
                    assert!(token.is_none(), "only one continuation should attach");
                    token = mcp.mcp_servers.into_iter().find_map(|server| match server {
                        McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                            Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
                        }
                        _ => None,
                    });
                    assert!(token.is_some(), "continued Work receives its scoped tools");
                    h.state
                        .store
                        .ingest(
                            resumed,
                            1,
                            &SessionBody::SessionStarted {
                                request_id,
                                agent_session_id: "fixture".into(),
                                indexed: Indexed {
                                    config_evidence: Some(Box::new(ConfigEvidence {
                                        attach_generation,
                                        config_revision: 1,
                                        completeness: ConfigCompleteness::Complete,
                                        actual: config,
                                    })),
                                    ..Default::default()
                                },
                                agent_home: None,
                            },
                        )
                        .unwrap();
                }
                CollectorFrame::DelegatedPrompt { session_id, .. } | CollectorFrame::Prompt { session_id, .. } => {
                    assert_eq!(session_id, resumed);
                    break token.expect("the prompt follows the selected worker attachment");
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    let worker_state = call(&worker_token, "work_current", json!({})).await;
    assert_eq!(worker_state["isError"], false, "{worker_state}");
    assert_eq!(worker_state["structuredContent"]["ticket"]["id"], ticket.id);
    assert_eq!(worker_state["structuredContent"]["operator_answers"], json!([]));
    assert_eq!(
        worker_state["structuredContent"]["delegated_answers"],
        json!([{"version":accepted["structuredContent"]["version"],
               "answer":"Delegated response within existing ticket scope: Use compact."}])
    );
    let (paused, enabled, revision): (i64, bool, i64) = conn
        .query_row(
            "SELECT (SELECT count(*) FROM work_tickets WHERE owner_id=r.owner_id AND hat_id=r.hat_id
                 AND project=r.project AND status='paused'),r.enabled,r.revision
             FROM work_runners r WHERE owner_id=?1 AND hat_id=?2 AND project='alpha'",
            [owner, &h.hat],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((paused, enabled, revision), (41, false, 1));
    h.state.shutdown.cancel();
}
