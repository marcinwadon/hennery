//! External MCP orchestrates a real Hennery host and isolated fake ACP adapter.
use hennery_host::{AgentCommand, HostConfig, identity::HostKey};
use hennery_kernel::{
    hosts::{Enrollment, Hosts},
    operator::Operator,
};
use hennery_sessions::{
    AppState,
    external_clients::{NewClient, RootGrant},
    store::Store,
};
use hennery_testkit::{FakeAsk, FakeScript, SCRIPT_ENV};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::sync::oneshot;

struct Harness {
    dir: tempfile::TempDir,
    state: AppState,
    url: String,
    root: String,
    token: String,
    listener: std::net::TcpListener,
    server: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    host: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
    stop: Option<oneshot::Sender<()>>,
    http: reqwest::Client,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.state.shutdown.cancel();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}
impl Harness {
    async fn new(script: FakeScript) -> Self {
        hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("collector.db");
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap().to_string_lossy().into_owned();
        let hosts = Hosts::open(&db).unwrap();
        let key = HostKey::from_seed([77; 32]);
        hosts
            .register(
                "host",
                &Enrollment {
                    public_key: key.public_key_hex(),
                    name: "Isolated host".into(),
                    platform: "test".into(),
                    host_version: "test".into(),
                },
                0,
            )
            .unwrap();
        let state = AppState::new(Store::open(&db).unwrap(), hosts, Operator::open(&db).unwrap());
        let _operator = hennery_testkit::operator_client(&state.operator);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        // Reserve the address across test-only collector restarts. Otherwise
        // parallel clients can claim the released port for an ephemeral socket
        // between shutdown and bind. Collector state and host connections are
        // still recreated against the durable database.
        let listener = listener.into_std().unwrap();
        let serving = tokio::net::TcpListener::from_std(listener.try_clone().unwrap()).unwrap();
        let server = tokio::spawn(hennery_sessions::serve(serving, state.clone()));
        let mut fake = AgentCommand::parse(env!("CARGO_BIN_EXE_hennery-fake-acp")).unwrap();
        let mut script = script;
        script.session_log = Some(dir.path().join("agent.jsonl").to_string_lossy().into_owned());
        script.log_prompts = true;
        fake.env
            .push((SCRIPT_ENV.into(), serde_json::to_string(&script).unwrap()));
        let mut cfg = HostConfig::new(
            format!("ws://{addr}/api/hosts/ws"),
            "host",
            key,
            dir.path().join("host"),
        );
        cfg.roster = hennery_host::roster::Roster::fixed([("fake".to_string(), fake)].into(), Default::default(), None);
        cfg.workspace_roots = vec![PathBuf::from(&root)];
        cfg.home = Some(dir.path().join("home"));
        std::fs::create_dir(cfg.home.as_ref().unwrap()).unwrap();
        cfg.idle_timeout = Duration::ZERO;
        cfg.reconnect_min = Duration::from_millis(20);
        cfg.reconnect_max = Duration::from_millis(100);
        let (stop, stopped) = oneshot::channel();
        let host = tokio::spawn(hennery_host::run_until(cfg, async {
            let _ = stopped.await;
        }));
        let mut h = Self {
            dir,
            state,
            url,
            root,
            token: String::new(),
            listener,
            server: Some(server),
            host: Some(host),
            stop: Some(stop),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        h.until(|| h.state.hub.is_ready("host")).await;
        h.token = h.grant(false, true, true);
        h
    }
    fn grant(&self, existing: bool, control: bool, transcript: bool) -> String {
        self.state
            .store
            .issue_external_client(&NewClient {
                scope: None,
                label: "External test".into(),
                hat_id: self.state.hosts.host("host").unwrap().unwrap().default_hat_id,
                roots: vec![RootGrant {
                    host_id: "host".into(),
                    root: self.root.clone(),
                }],
                read_metadata: true,
                existing_sessions: existing,
                read_transcript: transcript,
                control_sessions: control,
                session_capacity: None,
                expires_in_days: 1,
                never_expires: false,
                inbox_worker: false,
                read_events: false,
            })
            .unwrap()
            .1
    }
    async fn until(&self, condition: impl Fn() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !condition() {
            assert!(tokio::time::Instant::now() < deadline, "condition timed out");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn raw(&self, token: &str, tool: &str, args: Value) -> reqwest::Response {
        self.http
            .post(format!("{}/mcp/external/hennery", self.url))
            .bearer_auth(token)
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}}))
            .send()
            .await
            .unwrap()
    }
    async fn rpc_as(&self, token: &str, tool: &str, args: Value) -> Value {
        let response = self.raw(token, tool, args).await;
        assert_eq!(response.status(), 200, "{tool}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["result"]["isError"], false, "{tool}: {body}");
        body["result"]["structuredContent"]["data"].clone()
    }
    async fn rpc(&self, tool: &str, args: Value) -> Value {
        self.rpc_as(&self.token, tool, args).await
    }
    async fn tools_as(&self, token: &str) -> Vec<Value> {
        let body: Value = self
            .http
            .post(format!("{}/mcp/external/hennery", self.url))
            .bearer_auth(token)
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["result"]["tools"].as_array().unwrap().clone()
    }
    /// `session_read` as a client makes it: while the transcript index is
    /// catching up (`index_building`), the read is made again shortly,
    /// within a bound; the first answer that is not that.
    async fn read_body(&self, args: Value) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut reads = 0;
        loop {
            let body: Value = self
                .raw(&self.token, "session_read", args.clone())
                .await
                .json()
                .await
                .unwrap();
            reads += 1;
            if !(body["result"]["isError"] == true && body["result"]["content"][0]["text"] == "index_building") {
                return body;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the transcript index was still building after {reads} reads: {body}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    /// A `session_read` that succeeds, once the index is caught up.
    async fn read(&self, args: Value) -> Value {
        let body = self.read_body(args).await;
        assert_eq!(body["result"]["isError"], false, "session_read: {body}");
        body["result"]["structuredContent"]["data"].clone()
    }
    /// The code a `session_read` is refused with, once the index is caught
    /// up: `index_building` is not a refusal but a wait.
    async fn read_refused(&self, args: Value) -> String {
        let body = self.read_body(args).await;
        assert_eq!(body["result"]["isError"], true, "session_read: {body}");
        body["result"]["content"][0]["text"].as_str().unwrap().to_owned()
    }
    fn create_args(&self, key: &str) -> Value {
        json!({"request_key":key,"host_id":"host","cwd":self.root,"agent":"fake"})
    }
    async fn dispatched(&self, op: &Value) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let receipt = self
                .rpc("operation_get", json!({"operation_id":op["operation_id"]}))
                .await;
            if receipt["turn_id"].is_string() {
                return receipt;
            }
            assert!(tokio::time::Instant::now() < deadline, "{receipt}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn done(&self, id: &str) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let value = self
                .rpc("session_wait", json!({"operation_id":id,"timeout_ms":500}))
                .await;
            let op = &value["operation"];
            assert!(
                !matches!(
                    op["state"].as_str(),
                    Some("failed" | "cancelled" | "not_delivered" | "delivery_unknown")
                ),
                "operation failed: {value}"
            );
            if op["state"] == "completed" {
                return op.clone();
            }
            assert!(tokio::time::Instant::now() < deadline, "operation timed out: {value}");
        }
    }
    async fn create(&self, key: &str) -> Value {
        let op = self.rpc("session_create", self.create_args(key)).await;
        self.done(op["operation_id"].as_str().unwrap()).await
    }
    async fn action(&self, tool: &str, key: &str, session: &str) -> Value {
        let op = self.rpc(tool, json!({"request_key":key,"session_id":session})).await;
        self.done(op["operation_id"].as_str().unwrap()).await
    }
    fn log(&self, method: &str) -> usize {
        std::fs::read_to_string(self.dir.path().join("agent.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|line| serde_json::from_str::<Value>(line).is_ok_and(|v| v["method"] == method))
            .count()
    }
    async fn finish(mut self) {
        self.state.shutdown.cancel();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(host) = self.host.take() {
            host.await.unwrap().unwrap();
        }
        if let Some(server) = self.server.take() {
            server.await.unwrap().unwrap();
        }
    }
    async fn restart_collector(&mut self) {
        self.state.shutdown.cancel();
        self.server.take().unwrap().await.unwrap().unwrap();
        let listener = tokio::net::TcpListener::from_std(self.listener.try_clone().unwrap()).unwrap();
        let db = self.dir.path().join("collector.db");
        self.state = AppState::new(
            Store::open(&db).unwrap(),
            Hosts::open(&db).unwrap(),
            Operator::open(&db).unwrap(),
        );
        self.server = Some(tokio::spawn(hennery_sessions::serve(listener, self.state.clone())));
        self.until(|| self.state.hub.is_ready("host")).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collector_restart_recovers_the_same_running_operation_without_resending() {
    let mut h = Harness::new(FakeScript {
        chunks: vec!["one".into(); 10],
        chunk_delay_ms: 150,
        ..Default::default()
    })
    .await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap().to_owned();
    let op = h
        .rpc(
            "session_prompt",
            json!({"request_key":"survive","session_id":session,"text":"Continue through reconnect"}),
        )
        .await;
    let op = h.dispatched(&op).await;
    h.until(|| {
        h.state
            .store
            .turn_state(op["turn_id"].as_str().unwrap())
            .unwrap()
            .as_deref()
            == Some("started")
    })
    .await;
    h.restart_collector().await;
    let recovered = h.rpc("operation_get", json!({"request_key":"survive"})).await;
    assert_eq!(recovered["operation_id"], op["operation_id"]);
    assert_eq!(recovered["turn_id"], op["turn_id"]);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let current = h.rpc("operation_get", json!({"operation_id":op["operation_id"]})).await;
        if current["state"] == "completed" {
            assert_eq!(current["outcome"], "completed");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{current}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let duplicate = h
        .rpc(
            "session_prompt",
            json!({"request_key":"survive","session_id":session,"text":"Continue through reconnect"}),
        )
        .await;
    assert_eq!(duplicate["operation_id"], op["operation_id"]);
    assert_eq!(h.log("session/new"), 1);
    assert_eq!(h.log("session/prompt"), 1);
    h.action("session_close", "close", &session).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoking_a_client_cancels_queued_work_and_erases_undelivered_payloads() {
    let h = Harness::new(FakeScript {
        chunks: vec!["one".into(); 6],
        chunk_delay_ms: 150,
        ..Default::default()
    })
    .await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap();
    let first = h
        .rpc(
            "session_prompt",
            json!({"request_key":"first","session_id":session,"text":"Already accepted"}),
        )
        .await;
    let first = h.dispatched(&first).await;
    h.until(|| {
        h.state
            .store
            .turn_state(first["turn_id"].as_str().unwrap())
            .unwrap()
            .as_deref()
            == Some("started")
    })
    .await;
    let second = h
        .rpc(
            "session_prompt",
            json!({"request_key":"second","session_id":session,"text":"Must never be handed off"}),
        )
        .await;
    let capability = h.rpc("hennery_capabilities", json!({})).await;
    h.state
        .store
        .revoke_external_client(capability["client_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        h.raw(
            &h.token,
            "operation_get",
            json!({"operation_id":second["operation_id"]})
        )
        .await
        .status(),
        401
    );
    h.until(|| {
        h.state
            .store
            .turn_state(first["turn_id"].as_str().unwrap())
            .unwrap()
            .as_deref()
            == Some("ended")
    })
    .await;
    let conn = rusqlite::Connection::open(h.dir.path().join("collector.db")).unwrap();
    let (state, payload): (String, String) = conn
        .query_row(
            "SELECT state,args FROM external_operations WHERE id=?1",
            [second["operation_id"].as_str().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "cancelled");
    assert_eq!(payload, "{}");
    assert_eq!(h.log("session/prompt"), 1);
    assert!(second["turn_id"].is_null());
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transcript_pages_and_unicode_item_chunks_recover_full_long_responses() {
    let text = "🙂answer".repeat(5000);
    let h = Harness::new(FakeScript {
        chunks: vec![text.clone()],
        ..Default::default()
    })
    .await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap();
    let op = h
        .rpc(
            "session_prompt",
            json!({"request_key":"long","session_id":session,"text":"A long reply"}),
        )
        .await;
    h.done(op["operation_id"].as_str().unwrap()).await;
    let page = h.rpc("session_read", json!({"session_id":session})).await;
    assert_eq!(page["content_truncated"], true);
    let item = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["text"].is_string())
        .unwrap();
    let mut collected = String::new();
    let mut offset = 0;
    loop {
        let fragment = h
            .rpc(
                "session_read",
                json!({"session_id":session,"item_id":item["id"],"offset":offset,"version":item["version"]}),
            )
            .await;
        assert_eq!(fragment["offset"], offset);
        collected.push_str(fragment["item_json"].as_str().unwrap());
        match fragment["next_offset"].as_u64() {
            Some(next) => offset = next as usize,
            None => break,
        }
    }
    let whole: Value = serde_json::from_str(&collected).unwrap();
    assert_eq!(whole["text"], text);
    let mut ids = std::collections::BTreeSet::new();
    let mut cursor = None;
    loop {
        let mut args = json!({"session_id":session,"max_items":1});
        if let Some(c) = cursor {
            args["cursor"] = c;
        }
        let page = h.rpc("session_read", args).await;
        for i in page["items"].as_array().unwrap() {
            assert!(ids.insert(i["id"].as_str().unwrap().to_owned()));
        }
        cursor = page["next_cursor"].as_str().map(|s| json!(s));
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(ids.len(), page["items"].as_array().unwrap().len());
    h.action("session_close", "close", session).await;
    h.finish().await;
}

/// `session_read` after a turn with more questions than
/// `GROUP_MAX_QUESTIONS`: the answer that came after them is read, as the
/// index folds the turn within a window and elides nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_read_keeps_what_came_after_more_questions_than_the_cap() {
    let h = Harness::new(FakeScript::default()).await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap();
    let op = h
        .rpc(
            "session_prompt",
            json!({"request_key":"prompt","session_id":session,"text":"Please work"}),
        )
        .await;
    h.done(op["operation_id"].as_str().unwrap()).await;
    // Stored as the collector stores them, in the prompt's turn.
    let conn = rusqlite::Connection::open(h.dir.path().join("collector.db")).unwrap();
    let owner = h.state.store.owner_id().to_string();
    let turn: String = conn
        .query_row(
            "SELECT json_extract(body, '$.turn_id') FROM events WHERE session_id = ?1 AND kind = 'user_turn'
             ORDER BY event_id DESC LIMIT 1",
            [session],
            |r| r.get(0),
        )
        .unwrap();
    let write = |kind: &str, body: Value| {
        conn.execute(
            "INSERT INTO events(session_id, host_seq, kind, body, ts, owner_id)
             VALUES (?1, NULL, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?4)",
            rusqlite::params![session, kind, body.to_string(), owner],
        )
        .unwrap();
    };
    for n in 0..=hennery_view::cap::GROUP_MAX_QUESTIONS {
        let pending_id = format!("p{n}");
        write(
            "pending_opened",
            json!({"kind": "pending_opened", "pending_id": pending_id,
                   "indexed": {"turn_id": turn, "pending": {"id": pending_id, "kind": "permission", "option_ids": ["allow"]}},
                   "payload": {"toolCall": {"toolCallId": "c1", "title": "Write a.txt"},
                               "options": [{"optionId": "allow", "name": "Yes", "kind": "allow_once"}]}}),
        );
        write(
            "pending_resolved",
            json!({"pending_id": pending_id, "resolution": "delivered"}),
        );
    }
    write(
        "acp_update",
        json!({"kind": "acp_update", "indexed": {}, "payload": {"sessionId": "a", "update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "The answer after them."}}}}),
    );
    let page = h
        .rpc("session_read", json!({"session_id":session,"max_items":10}))
        .await;
    let items = page["items"].as_array().unwrap();
    assert!(
        items.iter().any(|item| item["text"] == "The answer after them."),
        "{page}"
    );
    assert!(!items.iter().any(|item| item["marker"] == "elided"), "{page}");
    h.action("session_close", "close", session).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_prompt_read_park_resume_and_close_are_real_scoped_operations() {
    let h = Harness::new(FakeScript::default()).await;
    let created = h.create("create").await;
    assert_eq!(
        created["result"]["launch_mode"],
        json!({"requested":null,"actual":null,"status":"runtime_default"})
    );
    let session = created["session_id"].as_str().unwrap();
    let list = h.rpc("session_list", json!({})).await;
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(list["sessions"][0]["session_id"], session);
    let first = h
        .rpc(
            "session_prompt",
            json!({"request_key":"prompt","session_id":session,"text":"Please work"}),
        )
        .await;
    let result = h.done(first["operation_id"].as_str().unwrap()).await;
    assert_eq!(result["outcome"], "completed");
    let transcript = h.rpc("session_read", json!({"session_id":session})).await;
    assert!(transcript.to_string().contains("Hello world"), "{transcript}");
    let user = transcript["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "user_turn")
        .unwrap();
    assert_eq!(user["origin"]["kind"], "external_client");
    assert_eq!(user["origin"]["operation_id"], first["operation_id"]);
    h.action("session_park", "park", session).await;
    assert_eq!(
        h.state.store.find_session(session).unwrap().unwrap().lifecycle,
        "parked"
    );
    h.action("session_resume", "resume", session).await;
    assert_eq!(
        h.state.store.find_session(session).unwrap().unwrap().lifecycle,
        "active"
    );
    h.action("session_park", "park-again", session).await;
    let prompted = h
        .rpc(
            "session_prompt",
            json!({"request_key":"auto-resume","session_id":session,"text":"Continue"}),
        )
        .await;
    h.done(prompted["operation_id"].as_str().unwrap()).await;
    h.action("session_close", "close", session).await;
    assert_eq!(
        h.state.store.find_session(session).unwrap().unwrap().lifecycle,
        "closed"
    );
    let transcript = h.rpc("session_read", json!({"session_id":session})).await;
    assert!(!transcript["items"].as_array().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_reports_permission_requests_without_granting_external_approval_authority() {
    let h = Harness::new(FakeScript {
        asks: vec![FakeAsk::Permission],
        ..Default::default()
    })
    .await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap();
    let prompt = h
        .rpc(
            "session_prompt",
            json!({"request_key":"prompt","session_id":session,"text":"Ask permission"}),
        )
        .await;
    h.until(|| !h.state.store.open_pending(session).unwrap().is_empty())
        .await;
    let waiting = h
        .rpc(
            "session_wait",
            json!({"operation_id":prompt["operation_id"],"timeout_ms":10000}),
        )
        .await;
    assert_eq!(waiting["waiting_on_operator"], true);
    assert_ne!(waiting["operation"]["state"], "completed");
    let answer: Value = h
        .raw(
            &h.token,
            "session_answer",
            json!({"session_id":session,"action":"allow"}),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(answer["result"]["isError"], true);
    assert_eq!(h.state.store.open_pending(session).unwrap().len(), 1);
    h.action("session_close", "close", session).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_retries_and_a_lost_response_never_create_or_prompt_twice() {
    let h = Harness::new(FakeScript::default()).await;
    drop(h.raw(&h.token, "session_create", h.create_args("lost-create")).await);
    let recovered = h.rpc("operation_get", json!({"request_key":"lost-create"})).await;
    let created = h.done(recovered["operation_id"].as_str().unwrap()).await;
    let session = created["session_id"].as_str().unwrap();
    let copies = futures::future::join_all((0..6).map(|_| h.rpc("session_create", h.create_args("lost-create")))).await;
    for copy in copies {
        assert_eq!(copy["operation_id"], recovered["operation_id"]);
        assert_eq!(copy["session_id"], session);
    }
    let args = json!({"request_key":"lost-prompt","session_id":session,"text":"Exactly once"});
    drop(h.raw(&h.token, "session_prompt", args.clone()).await);
    // Each retry answers with the one operation as it stands: its
    // `turn_id` is null until the worker opens the turn, and then that
    // turn's, never another's.
    let results = futures::future::join_all((0..6).map(|_| h.rpc("session_prompt", args.clone()))).await;
    let operation_id = results[0]["operation_id"].as_str().unwrap().to_owned();
    let mut turn_ids = std::collections::BTreeSet::new();
    for result in &results {
        assert_eq!(result["operation_id"], operation_id);
        match &result["turn_id"] {
            Value::Null => {}
            Value::String(turn) => {
                turn_ids.insert(turn.clone());
            }
            other => panic!("turn_id {other} in {result}"),
        }
    }
    assert!(turn_ids.len() <= 1, "one turn for one request: {turn_ids:?}");
    let prompted = h.done(&operation_id).await;
    let turn = prompted["turn_id"].as_str().expect("the operation has its turn");
    assert!(turn_ids.iter().all(|seen| seen == turn), "{turn_ids:?} vs {turn}");
    let late = h.rpc("session_prompt", args.clone()).await;
    assert_eq!(late["operation_id"], operation_id);
    assert_eq!(late["turn_id"], turn);
    let turns: i64 = rusqlite::Connection::open(h.dir.path().join("collector.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM turns WHERE session_id = ?1", [session], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(turns, 1, "exactly one turn from the one prompt");
    let conflict: Value = h
        .raw(
            &h.token,
            "session_prompt",
            json!({"request_key":"lost-prompt","session_id":session,"text":"Different request"}),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(conflict["result"]["isError"], true);
    assert_eq!(conflict["result"]["content"][0]["text"], "request_key_conflict");
    assert_eq!(h.log("session/new"), 1);
    assert_eq!(h.log("session/prompt"), 1);
    h.action("session_close", "close", session).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_prompts_queue_and_cancel_never_hits_a_newer_turn() {
    let h = Harness::new(FakeScript {
        chunks: vec!["A".into(), "B".into(), "C".into()],
        chunk_delay_ms: 400,
        ..Default::default()
    })
    .await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap();
    let first = h
        .rpc(
            "session_prompt",
            json!({"request_key":"first","session_id":session,"text":"First"}),
        )
        .await;
    let first = h.dispatched(&first).await;
    h.until(|| {
        h.state
            .store
            .find_session(session)
            .unwrap()
            .unwrap()
            .open_turn_id
            .is_some()
    })
    .await;
    let second = h
        .rpc(
            "session_prompt",
            json!({"request_key":"second","session_id":session,"text":"Second"}),
        )
        .await;
    assert_eq!(second["state"], "queued");
    let cancel = h
        .rpc(
            "session_cancel",
            json!({"request_key":"cancel-first","session_id":session,"turn_id":first["turn_id"]}),
        )
        .await;
    let cancelled = h.done(cancel["operation_id"].as_str().unwrap()).await;
    assert_eq!(cancelled["outcome"], "cancelled");
    let second = h.dispatched(&second).await;
    h.until(|| {
        h.state
            .store
            .find_session(session)
            .unwrap()
            .unwrap()
            .open_turn_id
            .as_deref()
            == second["turn_id"].as_str()
    })
    .await;
    let stale = h
        .rpc(
            "session_cancel",
            json!({"request_key":"stale-cancel","session_id":session,"turn_id":first["turn_id"]}),
        )
        .await;
    let old = h.done(stale["operation_id"].as_str().unwrap()).await;
    assert_eq!(old["outcome"], "cancelled");
    let completed = h.done(second["operation_id"].as_str().unwrap()).await;
    assert_eq!(completed["outcome"], "completed");
    h.action("session_close", "close", session).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_cross_client_and_noncanonical_paths_cannot_gain_execution() {
    let h = Harness::new(FakeScript::default()).await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap();
    let read_only = h.grant(true, false, false);
    let response = h
        .raw(
            &read_only,
            "session_prompt",
            json!({"request_key":"forbidden","session_id":session,"text":"No"}),
        )
        .await;
    assert_eq!(response.status(), 403);
    assert!(
        response.headers()["www-authenticate"]
            .to_str()
            .unwrap()
            .contains("hennery:sessions:control")
    );
    assert_eq!(
        h.raw(&read_only, "session_read", json!({"session_id":session}))
            .await
            .status(),
        403
    );
    let other = h.grant(false, true, true);
    for (tool, args) in [
        ("session_get", json!({"session_id":session})),
        ("session_read", json!({"session_id":session})),
        ("session_close", json!({"session_id":session,"request_key":"cross"})),
        ("operation_get", json!({"operation_id":created["operation_id"]})),
    ] {
        let body: Value = h.raw(&other, tool, args).await.json().await.unwrap();
        assert_eq!(body["result"]["isError"], true, "{tool}: {body}");
        assert_eq!(body["result"]["content"][0]["text"], "not_found");
    }
    let outside = h.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, PathBuf::from(&h.root).join("escape")).unwrap();
    let op = h
        .rpc(
            "session_create",
            json!({"request_key":"escape","host_id":"host","cwd":format!("{}/escape",h.root),"agent":"fake"}),
        )
        .await;
    h.until(|| {
        let conn = rusqlite::Connection::open(h.dir.path().join("collector.db")).unwrap();
        conn.query_row(
            "SELECT state='failed' FROM external_operations WHERE id=?1",
            [op["operation_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap()
    })
    .await;
    let failed = h.rpc("operation_get", json!({"operation_id":op["operation_id"]})).await;
    assert_eq!(failed["code"], "cwd_moved");
    assert!(
        h.state
            .store
            .find_session(op["session_id"].as_str().unwrap())
            .unwrap()
            .is_none()
    );
    h.action("session_close", "close", session).await;
    h.finish().await;
}

impl Harness {
    async fn terminal(&self, id: &Value) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let op = self.rpc("operation_get", json!({"operation_id":id})).await;
            if matches!(op["state"].as_str(), Some("completed" | "failed" | "cancelled")) {
                return op;
            }
            assert!(tokio::time::Instant::now() < deadline, "{op}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_config_clone_metadata_filters_and_usage_use_the_real_host() {
    let h = Harness::new(FakeScript {
        config_options: hennery_testkit::sample_config_options(),
        ..Default::default()
    })
    .await;
    let catalog = h
        .rpc(
            "runtime_catalog",
            json!({"host_id":"host","cwd":h.root,"agent":"fake","refresh":true}),
        )
        .await;
    assert!(!catalog["config_options"].as_array().unwrap().is_empty(), "{catalog}");
    let session = h.create("original").await["session_id"].as_str().unwrap().to_owned();
    let changed = h
        .rpc(
            "session_config",
            json!({"request_key":"model","session_id":session,"config_id":"model","value":"large"}),
        )
        .await;
    let changed = h.done(changed["operation_id"].as_str().unwrap()).await;
    assert_eq!(changed["result"]["effective"]["model"], "large");
    assert_eq!(
        changed["result"]["requested"],
        json!({"config_id":"model","value":"large"})
    );
    let toggle = h
        .rpc(
            "session_config",
            json!({"request_key":"fast","session_id":session,"config_id":"fast","value":true}),
        )
        .await;
    let toggled = h.done(toggle["operation_id"].as_str().unwrap()).await;
    assert_eq!(toggled["result"]["requested"]["value"], true);
    let updated=h.rpc("session_update",json!({"request_key":"rename","session_id":session,"title":"MCP title","sidebar_pinned":true,"idle_pinned":true})).await;
    h.done(updated["operation_id"].as_str().unwrap()).await;
    let detail = h.rpc("session_get", json!({"session_id":session})).await;
    assert_eq!(detail["session"]["title"], "MCP title");
    assert_eq!(detail["detail"]["idle_pinned"], true);
    let list = h
        .rpc(
            "session_list",
            json!({"filters":{"query":"MCP title","sidebar_pinned":true,"agent":"fake"},"limit":1}),
        )
        .await;
    assert_eq!(list["sessions"][0]["session_id"], session);
    let empty = h
        .rpc("session_list", json!({"filters":{"query":"no such title"}}))
        .await;
    assert!(empty["sessions"].as_array().unwrap().is_empty());
    let clone = h
        .rpc(
            "session_clone",
            json!({"request_key":"clone","source_session_id":session}),
        )
        .await;
    let cloned = h.done(clone["operation_id"].as_str().unwrap()).await;
    let other = cloned["session_id"].as_str().unwrap();
    assert_ne!(other, session);
    assert_eq!(
        cloned["result"]["launch_mode"],
        json!({"requested":"default","actual":"default","status":"confirmed"})
    );
    let cloned_detail = h.rpc("session_get", json!({"session_id":other})).await;
    assert_eq!(cloned_detail["detail"]["catalog"]["model"], "large");
    assert_eq!(cloned_detail["detail"]["catalog"]["axes"]["fast"], true);
    // Each fake ACP process starts its native IDs at fake-session-1. A
    // fresh session/new, rather than native string inequality, proves cloning.
    assert_eq!(h.log("session/load"), 0);
    assert!(h.log("session/new") >= 2);
    let usage = h.rpc("session_usage", json!({"session_id":other})).await;
    assert!(usage.get("family").is_none());
    assert_eq!(usage["session"]["turns"], 0);
    h.action("session_close", "close-original", &session).await;
    h.action("session_close", "close-clone", other).await;
    h.finish().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_answers_validate_schema_preserve_origin_and_do_not_approve_permissions() {
    let h = Harness::new(FakeScript {
        asks: vec![FakeAsk::Elicitation, FakeAsk::Permission],
        ..Default::default()
    })
    .await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    h.rpc(
        "session_prompt",
        json!({"request_key":"prompt","session_id":session,"text":"ask"}),
    )
    .await;
    h.until(|| !h.state.store.open_pending(&session).unwrap().is_empty())
        .await;
    let pending = h.rpc("session_pending", json!({"session_id":session})).await;
    let id = pending["pending"][0]["pending_id"].clone();
    let invalid=h.rpc("session_answer",json!({"request_key":"invalid","session_id":session,"pending_id":id,"action":"accept","content":{"name":123}})).await;
    let invalid = h.terminal(&invalid["operation_id"]).await;
    assert_eq!(invalid["code"], "invalid_answer");
    let answer=h.rpc("session_answer",json!({"request_key":"answer","session_id":session,"pending_id":id,"action":"accept","content":{"name":"MCP"}})).await;
    h.done(answer["operation_id"].as_str().unwrap()).await;
    h.until(|| {
        h.state
            .store
            .open_pending(&session)
            .unwrap()
            .iter()
            .any(|p| p.kind == hennery_proto::frames::PendingKind::Permission)
    })
    .await;
    let pending = h.rpc("session_pending", json!({"session_id":session})).await;
    let permission = pending["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["kind"] == "permission")
        .unwrap();
    let denied=h.rpc("session_answer",json!({"request_key":"no-permission","session_id":session,"pending_id":permission["pending_id"],"action":"accept","content":{}})).await;
    let denied = h.terminal(&denied["operation_id"]).await;
    assert_eq!(denied["code"], "operator_required");
    let conn = rusqlite::Connection::open(h.dir.path().join("collector.db")).unwrap();
    let origin: String = conn
        .query_row(
            "SELECT input_origin FROM answer_queue WHERE pending_id=?1",
            [id.as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&origin).unwrap()["kind"],
        "external_client"
    );
    h.action("session_close", "close", &session).await;
    h.finish().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_prompts_can_be_edited_and_withdrawn_without_replaying_original_keys() {
    let h = Harness::new(FakeScript {
        chunks: vec!["x".into(); 30],
        chunk_delay_ms: 100,
        ..Default::default()
    })
    .await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    let first = h
        .rpc(
            "session_prompt",
            json!({"request_key":"first","session_id":session,"text":"first"}),
        )
        .await;
    let first = h.dispatched(&first).await;
    h.until(|| {
        h.state
            .store
            .turn_state(first["turn_id"].as_str().unwrap())
            .unwrap()
            .as_deref()
            == Some("started")
    })
    .await;
    let original = json!({"request_key":"second","session_id":session,"text":"old text"});
    let second = h.rpc("session_prompt", original.clone()).await;
    let third = h
        .rpc(
            "session_prompt",
            json!({"request_key":"third","session_id":session,"text":"withdraw"}),
        )
        .await;
    let edit=h.rpc("session_queue_update",json!({"request_key":"edit","session_id":session,"operation_id":second["operation_id"],"text":"edited text"})).await;
    h.done(edit["operation_id"].as_str().unwrap()).await;
    let cancel = h
        .rpc(
            "operation_cancel",
            json!({"request_key":"withdraw","session_id":session,"operation_id":third["operation_id"]}),
        )
        .await;
    h.done(cancel["operation_id"].as_str().unwrap()).await;
    let queue = h.rpc("session_queue", json!({"session_id":session})).await;
    assert!(
        queue["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["text"] == "edited text")
    );
    let retry = h.rpc("session_prompt", original).await;
    assert_eq!(retry["operation_id"], second["operation_id"]);
    h.done(first["operation_id"].as_str().unwrap()).await;
    h.done(second["operation_id"].as_str().unwrap()).await;
    assert_eq!(h.terminal(&third["operation_id"]).await["state"], "cancelled");
    assert_eq!(h.log("session/prompt"), 2);
    let read = h.rpc("session_read", json!({"session_id":session})).await.to_string();
    assert!(read.contains("edited text"));
    assert!(!read.contains("old text"));
    h.action("session_close", "close", &session).await;
    h.finish().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunked_images_survive_retries_and_only_the_referencing_session_can_read_them() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let h = Harness::new(FakeScript::default()).await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    let data = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLbtAAAAABJRU5ErkJggg==";
    let bytes = STANDARD.decode(data).unwrap();
    let hash = hennery_kernel::secret::sha256_hex(&bytes);
    let begin=h.rpc("attachment_upload_begin",json!({"request_key":"upload","session_id":session,"mime_type":"image/png","size":bytes.len(),"sha256":hash})).await;
    let upload = h.done(begin["operation_id"].as_str().unwrap()).await["result"]["upload_id"].clone();
    let chunk = json!({"session_id":session,"upload_id":upload,"offset":0,"data_base64":data});
    h.rpc("attachment_upload_chunk", chunk.clone()).await;
    h.rpc("attachment_upload_chunk", chunk.clone()).await;
    let finish = h
        .rpc(
            "attachment_upload_finish",
            json!({"request_key":"finish-upload","session_id":session,"upload_id":upload}),
        )
        .await;
    assert_eq!(
        h.done(finish["operation_id"].as_str().unwrap()).await["result"]["sealed"],
        true
    );
    h.rpc("attachment_upload_chunk", chunk).await;
    let prompt = h
        .rpc(
            "session_prompt",
            json!({"request_key":"image-prompt","session_id":session,"attachments":[upload]}),
        )
        .await;
    h.done(prompt["operation_id"].as_str().unwrap()).await;
    let image = h
        .rpc("attachment_get", json!({"session_id":session,"sha256":hash,"limit":10}))
        .await;
    assert_eq!(
        STANDARD.decode(image["data_base64"].as_str().unwrap()).unwrap(),
        bytes[..10]
    );
    assert_eq!(image["next_offset"], 10);
    let other = h.create("other").await["session_id"].as_str().unwrap().to_owned();
    let forbidden: Value = h
        .raw(&h.token, "attachment_get", json!({"session_id":other,"sha256":hash}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(forbidden["result"]["isError"], true);
    let aborted = h
        .rpc(
            "attachment_upload_abort",
            json!({"request_key":"abort","session_id":session,"upload_id":upload}),
        )
        .await;
    h.done(aborted["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        h.rpc("attachment_get", json!({"session_id":session,"sha256":hash}))
            .await["data_base64"],
        data
    );
    h.action("session_close", "close", &session).await;
    h.action("session_close", "close-other", &other).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_chunks_enforce_offsets_content_ownership_and_reserved_byte_quotas() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let h = Harness::new(FakeScript::default()).await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    // Use the same signature-based PNG fixture contract as content's unit
    // tests, large enough to require three HTTP chunks.
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.resize(50_000, 1);
    let hash = hennery_kernel::secret::sha256_hex(&bytes);
    let args = json!({"request_key":"large-upload","session_id":session,"mime_type":"image/png","size":bytes.len(),"sha256":hash});
    let begin = h.rpc("attachment_upload_begin", args.clone()).await;
    let upload = h.done(begin["operation_id"].as_str().unwrap()).await["result"]["upload_id"].clone();
    assert_eq!(
        h.rpc("attachment_upload_begin", args).await["operation_id"],
        begin["operation_id"]
    );
    let misplaced:Value=h.raw(&h.token,"attachment_upload_chunk",json!({"session_id":session,"upload_id":upload,"offset":24576,"data_base64":STANDARD.encode(&bytes[24576..49152])})).await.json().await.unwrap();
    assert_eq!(misplaced["result"]["isError"], true);
    let other = h.grant(true, true, true);
    let denied: Value = h
        .raw(
            &other,
            "attachment_upload_status",
            json!({"session_id":session,"upload_id":upload}),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(denied["result"]["isError"], true);
    for (offset, chunk) in bytes.chunks(24576).enumerate() {
        h.rpc(
            "attachment_upload_chunk",
            json!({"session_id":session,"upload_id":upload,"offset":offset*24576,"data_base64":STANDARD.encode(chunk)}),
        )
        .await;
    }
    let mut changed = bytes[..24576].to_vec();
    changed[100] = 2;
    let conflict: Value = h
        .raw(
            &h.token,
            "attachment_upload_chunk",
            json!({"session_id":session,"upload_id":upload,"offset":0,"data_base64":STANDARD.encode(changed)}),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(conflict["result"]["isError"], true);
    let finish = h
        .rpc(
            "attachment_upload_finish",
            json!({"request_key":"seal-large","session_id":session,"upload_id":upload}),
        )
        .await;
    assert_eq!(
        h.done(finish["operation_id"].as_str().unwrap()).await["result"]["sealed"],
        true
    );
    let abort = h
        .rpc(
            "attachment_upload_abort",
            json!({"request_key":"abort-large","session_id":session,"upload_id":upload}),
        )
        .await;
    h.done(abort["operation_id"].as_str().unwrap()).await;
    for n in 0..5 {
        let begin=h.rpc("attachment_upload_begin",json!({"request_key":format!("quota-{n}"),"session_id":session,"mime_type":"image/png","size":5*1024*1024,"sha256":"a".repeat(64)})).await;
        let op = h.terminal(&begin["operation_id"]).await;
        if n < 4 {
            assert_eq!(op["state"], "completed");
        } else {
            assert_eq!(op["code"], "upload_limit");
        }
    }
    let caps = h.rpc("hennery_capabilities", json!({})).await;
    h.state
        .store
        .revoke_external_client(caps["client_id"].as_str().unwrap())
        .unwrap();
    let conn = rusqlite::Connection::open(h.dir.path().join("collector.db")).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT count(*) FROM external_uploads WHERE client_id=?1",
            [caps["client_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_advertises_the_complete_tool_surface_and_withheld_scopes_stay_withheld() {
    let h = Harness::new(FakeScript::default()).await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    let list = |token: String| {
        let http = h.http.clone();
        let url = h.url.clone();
        async move {
            let body: Value = http
                .post(format!("{url}/mcp/external/hennery"))
                .bearer_auth(token)
                .header("MCP-Protocol-Version", "2025-11-25")
                .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            body["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect::<std::collections::BTreeSet<_>>()
        }
    };
    let all = list(h.token.clone()).await;
    assert_eq!(all.iter().filter(|name| !name.starts_with("work_")).count(), 32);
    assert_eq!(all.len(), 46);
    for name in [
        "session_pending",
        "session_answer",
        "runtime_catalog",
        "session_config",
        "session_queue",
        "operation_cancel",
        "session_queue_update",
        "session_usage",
        "usage_limits",
        "session_update",
        "session_clone",
        "session_archive",
        "attachment_upload_begin",
        "attachment_upload_chunk",
        "attachment_upload_finish",
        "attachment_upload_abort",
        "attachment_upload_status",
        "attachment_get",
    ] {
        assert!(all.contains(name), "{name}");
    }
    let metadata = h.grant(true, false, false);
    let names = list(metadata.clone()).await;
    assert!(names.contains("runtime_catalog"));
    assert!(names.contains("session_usage"));
    assert!(names.contains("usage_limits"));
    assert!(!names.contains("session_answer"));
    assert!(!names.contains("session_pending"));
    assert!(!names.contains("attachment_get"));
    assert!(!names.contains("session_clone"));
    for (tool, args) in [
        (
            "session_answer",
            json!({"request_key":"denied","session_id":session,"pending_id":"guess","action":"cancel"}),
        ),
        (
            "session_config",
            json!({"request_key":"denied-config","session_id":session,"config_id":"model","value":"bypass"}),
        ),
        (
            "attachment_upload_chunk",
            json!({"session_id":session,"upload_id":"guess","offset":0,"data_base64":"AA=="}),
        ),
        (
            "runtime_catalog",
            json!({"host_id":"host","cwd":h.root,"agent":"fake","refresh":true}),
        ),
    ] {
        assert_eq!(h.raw(&metadata, tool, args).await.status(), 403, "{tool}");
    }
    assert_eq!(
        h.raw(&metadata, "session_pending", json!({"session_id":session}))
            .await
            .status(),
        403
    );
    let control = h.grant(true, true, false);
    let names = list(control.clone()).await;
    assert!(names.contains("session_answer"));
    assert!(!names.contains("attachment_get"));
    h.rpc_as(&metadata, "session_usage", json!({"session_id":session}))
        .await;
    h.action("session_close", "close", &session).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_auto_resumes_a_parked_session_before_admission() {
    let h = Harness::new(FakeScript::default()).await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    h.action("session_park", "park", &session).await;
    let prompt = h
        .rpc(
            "session_prompt",
            json!({"request_key":"resume-and-prompt","session_id":session,"text":"continue after parking"}),
        )
        .await;
    h.done(prompt["operation_id"].as_str().unwrap()).await;
    assert_eq!(h.log("session/load"), 1);
    assert_eq!(h.log("session/prompt"), 1);
    h.action("session_close", "close", &session).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_mcp_connection_controls_two_hats_on_two_real_hosts() {
    use hennery_kernel::hats::{HatChange, NewRule};
    use hennery_sessions::external_clients::GrantScope;
    let mut h = Harness::new(FakeScript {
        config_options: hennery_testkit::sample_config_options(),
        ..Default::default()
    })
    .await;
    let default_hat = h.state.hosts.host("host").unwrap().unwrap().default_hat_id;
    let HatChange::Done(second) = h.state.hosts.create_hat("Second", None, 0).unwrap() else {
        panic!()
    };
    let second_root = PathBuf::from(&h.root).join("second");
    std::fs::create_dir(&second_root).unwrap();
    let second_root = second_root.to_string_lossy().into_owned();
    let key = HostKey::from_seed([78; 32]);
    h.state
        .hosts
        .register(
            "host2",
            &Enrollment {
                public_key: key.public_key_hex(),
                name: "Second isolated host".into(),
                platform: "test".into(),
                host_version: "test".into(),
            },
            0,
        )
        .unwrap();
    for host in ["host", "host2"] {
        h.state
            .hosts
            .replace_path_rules(
                host,
                &[NewRule {
                    prefix: second_root.clone(),
                    hat_id: second.id.clone(),
                    verified: true,
                }],
            )
            .unwrap();
    }
    let mut cfg = HostConfig::new(
        h.url.replacen("http:", "ws:", 1) + "/api/hosts/ws",
        "host2",
        key,
        h.dir.path().join("host2"),
    );
    let mut fake = AgentCommand::parse(env!("CARGO_BIN_EXE_hennery-fake-acp")).unwrap();
    fake.env.push((
        SCRIPT_ENV.into(),
        serde_json::to_string(&FakeScript {
            config_options: hennery_testkit::sample_config_options(),
            ..Default::default()
        })
        .unwrap(),
    ));
    cfg.roster = hennery_host::roster::Roster::fixed([("fake".to_string(), fake)].into(), Default::default(), None);
    cfg.workspace_roots = vec![PathBuf::from(&h.root)];
    cfg.home = Some(h.dir.path().join("home2"));
    std::fs::create_dir(cfg.home.as_ref().unwrap()).unwrap();
    cfg.idle_timeout = Duration::ZERO;
    let shutdown = h.state.shutdown.clone();
    let second_host = tokio::spawn(hennery_host::run_until(cfg, async move { shutdown.cancelled().await }));
    h.until(|| h.state.hub.is_ready("host2")).await;
    h.token = h
        .state
        .store
        .issue_external_client(&NewClient {
            label: "Multi-scope fixture".into(),
            hat_id: String::new(),
            roots: vec![],
            scope: Some(GrantScope {
                hat_ids: vec![default_hat.clone(), second.id.clone()],
                all_hats: false,
                roots: ["host", "host2"]
                    .into_iter()
                    .map(|host| RootGrant {
                        host_id: host.into(),
                        root: h.root.clone(),
                    })
                    .collect(),
                all_hosts: false,
            }),
            read_metadata: true,
            read_transcript: true,
            control_sessions: true,
            existing_sessions: false,
            session_capacity: None,
            expires_in_days: 1,
            never_expires: false,
            inbox_worker: false,
            read_events: false,
        })
        .unwrap()
        .1;
    assert_eq!(
        h.rpc("host_list", json!({})).await["hosts"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        h.rpc("hennery_capabilities", json!({})).await["hats"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for (n, (host, cwd, hat)) in [
        ("host", &h.root, &default_hat),
        ("host", &second_root, &second.id),
        ("host2", &h.root, &default_hat),
        ("host2", &second_root, &second.id),
    ]
    .into_iter()
    .enumerate()
    {
        let catalog = h
            .rpc(
                "runtime_catalog",
                json!({"host_id":host,"cwd":cwd,"agent":"fake","refresh":true}),
            )
            .await;
        assert!(!catalog["config_options"].as_array().unwrap().is_empty());
        let receipt = h
            .rpc(
                "session_create",
                json!({"request_key":format!("create-{n}"),"host_id":host,"cwd":cwd,"agent":"fake"}),
            )
            .await;
        let operation = h.done(receipt["operation_id"].as_str().unwrap()).await;
        let session = operation["session_id"].as_str().unwrap();
        let stored = h.state.store.find_session(session).unwrap().unwrap();
        assert_eq!(stored.host_id, host);
        assert_eq!(&stored.hat_id, hat);
        let prompt = h
            .rpc(
                "session_prompt",
                json!({"request_key":format!("prompt-{n}"),"session_id":session,"text":"Work in the selected scope"}),
            )
            .await;
        h.done(prompt["operation_id"].as_str().unwrap()).await;
        assert!(
            h.rpc("session_read", json!({"session_id":session}))
                .await
                .to_string()
                .contains("Hello world")
        );
        h.action("session_park", &format!("park-{n}"), session).await;
        h.action("session_resume", &format!("resume-{n}"), session).await;
        h.action("session_close", &format!("close-{n}"), session).await;
    }
    let second_hat_sessions = h.rpc("session_list", json!({"filters":{"hat_id":second.id}})).await;
    assert_eq!(second_hat_sessions["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(
        h.rpc("session_list", json!({"filters":{"host_id":"host2"}})).await["sessions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let HatChange::Done(excluded) = h.state.hosts.create_hat("Excluded", None, 0).unwrap() else {
        panic!()
    };
    h.state
        .hosts
        .replace_path_rules(
            "host",
            &[NewRule {
                prefix: second_root.clone(),
                hat_id: excluded.id,
                verified: true,
            }],
        )
        .unwrap();
    let denied: Value = h
        .raw(
            &h.token,
            "session_create",
            json!({"request_key":"denied","host_id":"host","cwd":second_root,"agent":"fake"}),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(denied["result"]["isError"], true);
    h.state.shutdown.cancel();
    second_host.await.unwrap().unwrap();
    h.finish().await;
}
#[tokio::test]
async fn capabilities_report_limits_and_tool_descriptions_mention_them() {
    let h = Harness::new(FakeScript::default()).await;
    let (_, token) = h
        .state
        .store
        .issue_external_client(&NewClient {
            scope: None,
            label: "capped".into(),
            hat_id: h.state.hosts.host("host").unwrap().unwrap().default_hat_id,
            roots: vec![RootGrant {
                host_id: "host".into(),
                root: h.root.clone(),
            }],
            read_metadata: true,
            existing_sessions: false,
            read_transcript: false,
            control_sessions: true,
            session_capacity: Some(7),
            expires_in_days: 1,
            never_expires: false,
            inbox_worker: false,
            read_events: false,
        })
        .unwrap();
    let caps = h.rpc_as(&token, "hennery_capabilities", json!({})).await;
    assert_eq!(
        caps["limits"],
        json!({"session_capacity":7,"create_rate":{"limit":16,"window_secs":60},"pending_operations":32,"operation_receipts":4096,"max_page":50})
    );
    assert_eq!(caps["max_page"], 50);
    let tools = h.tools_as(&token).await;
    for name in ["session_create", "session_clone"] {
        let d = tools.iter().find(|t| t["name"] == name).unwrap()["description"]
            .as_str()
            .unwrap();
        assert!(
            d.contains("live session capacity") && d.contains("hennery_capabilities.limits"),
            "{name}: {d}"
        );
    }
}
/// A grant's end goes out as `never_expires` with `expires_at` for a dated
/// one and `null` for one with no end date: a JavaScript client cannot hold
/// `i64::MAX`, and a date made of it is nonsense. The management list says
/// the same.
#[tokio::test]
async fn capabilities_say_whether_the_grant_ends() {
    let h = Harness::new(FakeScript::default()).await;
    let dated = h.rpc("hennery_capabilities", json!({})).await;
    assert_eq!(dated["never_expires"], false, "{dated}");
    assert!(
        dated["expires_at"]
            .as_i64()
            .is_some_and(|at| at > hennery_kernel::secret::unix_now()),
        "{dated}"
    );
    let (open, token) = h
        .state
        .store
        .issue_external_client(&NewClient {
            scope: None,
            label: "open-ended".into(),
            hat_id: h.state.hosts.host("host").unwrap().unwrap().default_hat_id,
            roots: vec![RootGrant {
                host_id: "host".into(),
                root: h.root.clone(),
            }],
            read_metadata: true,
            existing_sessions: false,
            read_transcript: false,
            control_sessions: false,
            session_capacity: None,
            expires_in_days: 0,
            never_expires: true,
            inbox_worker: false,
            read_events: false,
        })
        .unwrap();
    let caps = h.rpc_as(&token, "hennery_capabilities", json!({})).await;
    assert_eq!(caps["never_expires"], true, "{caps}");
    assert!(caps["expires_at"].is_null(), "{caps}");
    let listed = h.state.store.external_clients().unwrap();
    let row = listed.iter().find(|c| c.client_id == open.client_id).unwrap();
    let row = serde_json::to_value(row).unwrap();
    assert_eq!(
        (row["never_expires"].clone(), row["expires_at"].clone()),
        (json!(true), Value::Null)
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_applies_hat_defaults_under_explicit_config_like_the_launcher() {
    use hennery_kernel::secret::unix_now;
    use hennery_testkit::{PUBLIC_URL, owner_phc};
    let h = Harness::new(FakeScript {
        config_options: hennery_testkit::sample_config_options(),
        ..Default::default()
    })
    .await;
    let hat = h.state.hosts.host("host").unwrap().unwrap().default_hat_id;
    let operator = h
        .state
        .operator
        .open_session("test", &owner_phc(&h.state.operator), unix_now())
        .unwrap()
        .unwrap();
    // The values for all hats lie under the hat's: the owner's effort fills
    // in, the owner's protocol does not, as the hat names v1 itself.
    let saved = h
        .http
        .put(format!("{}/api/session-defaults?agent=fake", h.url))
        .header("origin", PUBLIC_URL)
        .header("cookie", format!("__Host-hennery_session={operator}"))
        .json(&json!({"revision":0,"config":{"protocol":"v2","model":"small","axes":{"effort":"high"}}}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200);
    let saved = h
        .http
        .put(format!("{}/api/hats/{hat}/session-defaults?agent=fake", h.url))
        .header("origin", PUBLIC_URL)
        .header("cookie", format!("__Host-hennery_session={operator}"))
        .json(&json!({"revision":0,"config":{"protocol":"v1","model":"large","mode":"bypass","axes":{"fast":true}}}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200);
    let defaulted = h.create("defaulted").await;
    assert_eq!(
        defaulted["result"]["launch_mode"],
        json!({"requested":"bypass","actual":"bypass","status":"confirmed"})
    );
    let session = defaulted["session_id"].as_str().unwrap();
    let detail = h.rpc("session_get", json!({"session_id":session})).await;
    assert_eq!(detail["detail"]["catalog"]["mode"], "bypass", "{detail}");
    assert_eq!(detail["detail"]["catalog"]["model"], "large", "{detail}");
    assert_eq!(detail["detail"]["catalog"]["axes"]["fast"], true, "{detail}");
    assert_eq!(detail["detail"]["catalog"]["axes"]["effort"], "high", "{detail}");
    let row = h.state.store.find_session(session).unwrap().unwrap();
    assert_eq!(row.config.protocol, hennery_proto::frames::AcpProtocolPreference::V1);
    let explicit = h
        .rpc(
            "session_create",
            json!({"request_key":"explicit","host_id":"host","cwd":h.root,"agent":"fake","config":{"mode":"plan"}}),
        )
        .await;
    let explicit = h.done(explicit["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        explicit["result"]["launch_mode"],
        json!({"requested":"plan","actual":"plan","status":"confirmed"})
    );
    let other = explicit["session_id"].as_str().unwrap();
    let detail = h.rpc("session_get", json!({"session_id":other})).await;
    assert_eq!(detail["detail"]["catalog"]["mode"], "plan", "{detail}");
    assert_eq!(detail["detail"]["catalog"]["model"], "large", "{detail}");
    let updated = h
        .rpc(
            "session_config",
            json!({"request_key":"switch-mode","session_id":other,"config_id":"mode","value":"bypass"}),
        )
        .await;
    h.done(updated["operation_id"].as_str().unwrap()).await;
    let replayed = h.rpc("operation_get", json!({"request_key":"explicit"})).await;
    assert_eq!(replayed["result"]["launch_mode"], explicit["result"]["launch_mode"]);
    h.action("session_close", "close-defaulted", session).await;
    h.action("session_close", "close-explicit", other).await;
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_reports_a_mode_the_adapter_did_not_apply() {
    let h = Harness::new(FakeScript {
        config_options: hennery_testkit::sample_config_options(),
        config_error: Some("Mode switch refused".into()),
        ..Default::default()
    })
    .await;
    let mut args = h.create_args("mismatch");
    args["config"] = json!({"mode":"bypass"});
    let admitted = h.rpc("session_create", args.clone()).await;
    let started = h.done(admitted["operation_id"].as_str().unwrap()).await;
    let expected = json!({"requested":"bypass","actual":"default","status":"mismatch"});
    assert_eq!(started["result"]["launch_mode"], expected);
    let replayed = h.rpc("session_create", args).await;
    assert_eq!(replayed["operation_id"], started["operation_id"]);
    assert_eq!(replayed["result"]["launch_mode"], expected);
    assert_eq!(h.log("session/new"), 1);
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_marks_a_mode_request_without_readback_as_unverified() {
    let h = Harness::new(FakeScript::default()).await;
    let mut args = h.create_args("unverified");
    args["config"] = json!({"mode":"bypass"});
    let admitted = h.rpc("session_create", args).await;
    let started = h.done(admitted["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        started["result"]["launch_mode"],
        json!({"requested":"bypass","actual":null,"status":"unverified"})
    );
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_steers_two_followups_into_the_blocked_external_turn() {
    let h = Harness::new(FakeScript {
        asks: vec![FakeAsk::Permission],
        steering_outcome: Some("injected".into()),
        ..Default::default()
    })
    .await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    h.rpc(
        "session_prompt",
        json!({"request_key":"start","session_id":session,"text":"first"}),
    )
    .await;
    h.until(|| !h.state.store.open_pending(&session).unwrap().is_empty())
        .await;
    let turn = h
        .state
        .store
        .find_session(&session)
        .unwrap()
        .unwrap()
        .open_turn_id
        .unwrap();
    let client = h.rpc("hennery_capabilities", json!({})).await["client_id"].clone();
    for text in ["second", "third"] {
        let args = json!({"request_key":text,"session_id":session,"text":text});
        let op = h.rpc("session_prompt", args.clone()).await;
        h.until(|| {
            h.state
                .store
                .events(&session, 0, 256)
                .unwrap()
                .iter()
                .any(|e| e.kind == "user_steering" && e.body["origin"]["operation_id"] == op["operation_id"])
        })
        .await;
        let repeat = h.rpc("session_prompt", args).await;
        assert_eq!(repeat["operation_id"], op["operation_id"]);
        assert_eq!(repeat["turn_id"], turn);
        assert_eq!(
            repeat["result"],
            json!({"delivery":"steering","turn_id":turn,"admission":"confirmed"})
        );
        assert_eq!(repeat["state"], "running");
        let wait = h
            .rpc(
                "session_wait",
                json!({"operation_id":op["operation_id"],"timeout_ms":0}),
            )
            .await;
        assert_eq!(wait["operation"], repeat);
        assert_eq!(wait["waiting_on_operator"], true);
        let event = h
            .state
            .store
            .events(&session, 0, 256)
            .unwrap()
            .into_iter()
            .find(|e| e.kind == "user_steering" && e.body["origin"]["operation_id"] == op["operation_id"])
            .unwrap();
        assert_eq!(event.body["origin"]["client_id"], client);
        assert_eq!(event.body["content"][0]["text"], text);
    }
    let q = h
        .rpc(
            "session_prompt",
            json!({"session_id":session,"request_key":"explicit","text":"later","delivery":"queue"}),
        )
        .await;
    h.rpc(
        "session_prompt",
        json!({"session_id":session,"request_key":"tail","text":"even later"}),
    )
    .await;
    assert!(q["turn_id"].is_null());
    let cancel = h
        .rpc(
            "session_cancel",
            json!({"session_id":session,"request_key":"end","turn_id":turn}),
        )
        .await;
    h.done(cancel["operation_id"].as_str().unwrap()).await;
    let done = h.rpc("operation_get", json!({"request_key":"third"})).await;
    assert_eq!(done["state"], "completed");
    assert_eq!(done["outcome"], "cancelled");
    h.until(|| h.log("session/prompt") == 2).await;
    assert_eq!(h.log("_session/steering"), 2);
    h.finish().await;
}

async fn external_steering_adapter_response(outcome: &str, expected: &str) {
    let h = Harness::new(FakeScript {
        steering_outcome: Some(outcome.into()),
        asks: vec![FakeAsk::Permission],
        ..Default::default()
    })
    .await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    h.rpc(
        "session_prompt",
        json!({"request_key":"start","session_id":session,"text":"first"}),
    )
    .await;
    h.until(|| !h.state.store.open_pending(&session).unwrap().is_empty())
        .await;
    let args = json!({"session_id":session,"request_key":"hint","text":"second"});
    let op = h.rpc("session_prompt", args.clone()).await;
    h.until(|| h.log("_session/steering") == 1).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let op = h.rpc("operation_get", json!({"operation_id":op["operation_id"]})).await;
        if op["state"] == expected {
            if expected == "failed" {
                assert_eq!(op["code"], "steering_rejected");
                assert!(op["result"]["reason"].as_str().is_some_and(|s| !s.is_empty()));
            }
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{op}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(h.rpc("session_prompt", args).await["operation_id"], op["operation_id"]);
    if expected == "queued" {
        let target = h
            .state
            .store
            .find_session(&session)
            .unwrap()
            .unwrap()
            .open_turn_id
            .unwrap();
        h.rpc(
            "session_cancel",
            json!({"request_key":"end","session_id":session,"turn_id":target}),
        )
        .await;
        h.until(|| h.log("session/prompt") == 2).await;
        let receipt = h.rpc("operation_get", json!({"request_key":"hint"})).await;
        assert_eq!(receipt["result"]["delivery"], "turn");
        assert_ne!(receipt["turn_id"], target);
    }
    assert_eq!(h.log("_session/steering"), 1);
    h.finish().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_missing_method_restores_original_prompt_once() {
    external_steering_adapter_response("method_not_found", "queued").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_invalid_steering_request_fails_without_retry() {
    external_steering_adapter_response("invalid_params", "failed").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_ambiguous_steering_request_stays_unknown() {
    external_steering_adapter_response("internal_error", "delivery_unknown").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_external_steering_ack_after_restart_preserves_image_origin_and_target() {
    let gate_dir = tempfile::tempdir().unwrap();
    let gate = gate_dir.path().join("ack");
    let mut h = Harness::new(FakeScript {
        asks: vec![FakeAsk::Permission],
        steering_outcome: Some("injected".into()),
        steering_gate: Some(gate.display().to_string()),
        ..Default::default()
    })
    .await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    let other = h.create("other").await["session_id"].as_str().unwrap().to_owned();
    let hash = hennery_kernel::secret::sha256_hex(b"\x89PNG\r\n\x1a\n");
    let begin = h
        .rpc(
            "attachment_upload_begin",
            json!({"request_key":"upload","session_id":session,"mime_type":"image/png","size":8,"sha256":hash}),
        )
        .await;
    let upload = h.done(begin["operation_id"].as_str().unwrap()).await["result"]["upload_id"].clone();
    h.rpc(
        "attachment_upload_chunk",
        json!({"session_id":session,"upload_id":upload,"offset":0,"data_base64":"iVBORw0KGgo="}),
    )
    .await;
    let finish = h
        .rpc(
            "attachment_upload_finish",
            json!({"request_key":"seal","session_id":session,"upload_id":upload}),
        )
        .await;
    h.done(finish["operation_id"].as_str().unwrap()).await;

    let start = h
        .rpc(
            "session_prompt",
            json!({"request_key":"start","session_id":session,"text":"first"}),
        )
        .await;
    let first = h.dispatched(&start).await["turn_id"].clone();
    h.until(|| !h.state.store.open_pending(&session).unwrap().is_empty())
        .await;
    let pending = h.state.store.open_pending(&session).unwrap().remove(0).pending_id;
    let args = json!({"request_key":"hint","session_id":session,"text":"look","attachments":[upload]});
    let hint = h.rpc("session_prompt", args.clone()).await;
    h.until(|| h.log("_session/steering") == 1).await;
    let client = h.rpc("hennery_capabilities", json!({})).await["client_id"].clone();
    let target = h.rpc("session_queue", json!({"session_id":session})).await["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["operation_id"] == hint["operation_id"])
        .unwrap()
        .clone();
    assert_eq!(target["turn_id"], first);
    assert_eq!(target["withdrawable"], false);
    assert_eq!(target["delivery"], "steering");
    let cancel = h
        .rpc(
            "operation_cancel",
            json!({"request_key":"withdraw","session_id":session,"operation_id":hint["operation_id"]}),
        )
        .await;
    assert_eq!(h.terminal(&cancel["operation_id"]).await["code"], "not_queued");
    let refused: Value = h
        .raw(&h.token, "attachment_get", json!({"session_id":session,"sha256":hash}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(refused["result"]["isError"], true);

    h.restart_collector().await;
    let recovered = h.rpc("session_prompt", args.clone()).await;
    assert_eq!(recovered["operation_id"], hint["operation_id"]);
    assert_eq!(recovered["turn_id"], first);
    assert_eq!(recovered["state"], "delivery_unknown");
    // Another client's eligible hint waits behind the unresolved request.
    let token = h.grant(true, true, true);
    let tail = h
        .rpc_as(
            &token,
            "session_prompt",
            json!({"request_key":"tail","session_id":session,"text":"wait"}),
        )
        .await;
    let op = hennery_testkit::operator_client(&h.state.operator);
    let response = op
        .post(format!("{}/api/sessions/{session}/pending/{pending}/answer", h.url))
        .json(&json!({"option_id":"allow"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    h.until(|| h.state.store.turn_state(first.as_str().unwrap()).unwrap().as_deref() == Some("ended"))
        .await;
    let held = h
        .rpc_as(&token, "operation_get", json!({"operation_id":tail["operation_id"]}))
        .await;
    assert_eq!(held["state"], "queued");
    assert_eq!(h.log("session/prompt"), 1);
    let response = op
        .post(format!("{}/api/sessions/{session}/prompt", h.url))
        .json(&json!({"content":[{"type":"text","text":"operator starts a later turn"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let newer: Value = response.json().await.unwrap();
    h.until(|| !h.state.store.open_pending(&session).unwrap().is_empty())
        .await;
    let before = h.state.store.max_event_id().unwrap();
    let unresolved = h
        .rpc(
            "session_wait",
            json!({"operation_id":hint["operation_id"],"timeout_ms":0}),
        )
        .await;
    assert_eq!(unresolved["operation"]["state"], "delivery_unknown");
    assert_eq!(unresolved["waiting_on_operator"], false);
    std::fs::write(gate, "").unwrap();
    h.until(|| {
        h.state
            .store
            .events(&session, before, 256)
            .unwrap()
            .iter()
            .any(|event| event.kind == "user_steering")
    })
    .await;
    let confirmed = h.done(hint["operation_id"].as_str().unwrap()).await;
    assert_eq!(confirmed["turn_id"], first);
    assert_eq!(confirmed["outcome"], "completed");
    assert_eq!(confirmed["result"]["admission"], "confirmed");
    let settled_wait = h
        .rpc(
            "session_wait",
            json!({"operation_id":hint["operation_id"],"timeout_ms":0}),
        )
        .await;
    assert_eq!(settled_wait["waiting_on_operator"], false);
    assert_eq!(h.rpc("session_prompt", args).await, confirmed);
    let raw = h.state.store.events(&session, before, 256).unwrap();
    let event = raw.iter().find(|e| e.kind == "user_steering").unwrap();
    assert_eq!(
        event.body["origin"],
        json!({"kind":"external_client","client_id":client,"operation_id":hint["operation_id"],"inbox_worker":false})
    );
    assert_eq!(event.body["turn_id"], first);
    assert!(event.body["display_at"].as_i64().unwrap() < before);
    assert_eq!(event.body["content"][1]["sha256"], hash);
    let history = h
        .rpc(
            "session_read",
            json!({"session_id":session,"before_turn":newer["turn_id"]}),
        )
        .await
        .to_string();
    assert!(history.contains("look") && history.contains(&hash), "{history}");
    assert_eq!(h.log("_session/steering"), 1);
    let abort = h
        .rpc(
            "attachment_upload_abort",
            json!({"request_key":"abort","session_id":session,"upload_id":upload}),
        )
        .await;
    h.done(abort["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        h.rpc("attachment_get", json!({"session_id":session,"sha256":hash}))
            .await["data_base64"],
        "iVBORw0KGgo="
    );
    let refused: Value = h
        .raw(&h.token, "attachment_get", json!({"session_id":other,"sha256":hash}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(refused["result"]["isError"], true);
    h.state
        .store
        .delete_session(
            &session,
            Some(&hennery_sessions::store::Unattached {
                lifecycle: "active".into(),
                presumed_parked: false,
            }),
        )
        .unwrap();
    assert!(h.state.store.attachment(&hash).unwrap().is_none());
    let gone = h.rpc("operation_get", json!({"request_key":"hint"})).await;
    assert_eq!(gone["code"], "gone");
    assert!(gone["result"].is_null());
    assert!(gone["turn_id"].is_null());
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoked_external_grant_prevents_late_confirmed_miss_from_requeuing() {
    let gates = tempfile::tempdir().unwrap();
    let gate = gates.path().join("ack");
    let h = Harness::new(FakeScript {
        asks: vec![FakeAsk::Permission],
        steering_outcome: Some("promptRequired".into()),
        steering_gate: Some(gate.display().to_string()),
        ..Default::default()
    })
    .await;
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    h.rpc(
        "session_prompt",
        json!({"request_key":"start","session_id":session,"text":"first"}),
    )
    .await;
    h.until(|| !h.state.store.open_pending(&session).unwrap().is_empty())
        .await;
    let hint = h
        .rpc(
            "session_prompt",
            json!({"request_key":"hint","session_id":session,"text":"later"}),
        )
        .await;
    h.until(|| h.log("_session/steering") == 1).await;
    h.state
        .store
        .revoke_external_client(
            h.rpc("hennery_capabilities", json!({})).await["client_id"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
    std::fs::write(gate, "").unwrap();
    h.until(|| {
        h.state
            .store
            .events(&session, 0, 128)
            .unwrap()
            .iter()
            .any(|e| e.kind == "steering_result")
    })
    .await;
    let conn = rusqlite::Connection::open(h.dir.path().join("collector.db")).unwrap();
    let row: (String, String, Option<String>) = conn
        .query_row(
            "SELECT state,args,turn_id FROM external_operations WHERE id=?1",
            [hint["operation_id"].as_str().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, ("cancelled".into(), "{}".into(), None));
    assert_eq!(h.log("session/prompt"), 1);
    h.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_and_close_archive_execute_without_additional_confirmation() {
    let h = Harness::new(FakeScript::default()).await;
    let created = h.create("archive-existing").await;
    let session = created["session_id"].as_str().unwrap();
    h.action("session_close", "close-existing", session).await;
    let archived = h.action("session_archive", "archive", session).await;
    assert_eq!(archived["result"]["lifecycle"], "archived");
    let retry = h
        .rpc("session_archive", json!({"request_key":"archive","session_id":session}))
        .await;
    assert_eq!(retry["operation_id"], archived["operation_id"]);
    let created = h.create("close-and-archive").await;
    let session = created["session_id"].as_str().unwrap();
    let queued = h
        .rpc(
            "session_close",
            json!({"request_key":"close-archive","session_id":session,"archive":true}),
        )
        .await;
    let closed = h.done(queued["operation_id"].as_str().unwrap()).await;
    assert_eq!(closed["result"]["lifecycle"], "archived");
    assert_eq!(
        h.state.store.find_session(session).unwrap().unwrap().lifecycle,
        "archived"
    );
    h.finish().await;
}

#[tokio::test]
async fn mcp_config_switch_preserves_protocol_for_explicit_and_prompt_resume() {
    use hennery_proto::frames::AcpProtocolPreference;
    let h = Harness::new(FakeScript {
        config_options: hennery_testkit::sample_config_options(),
        ..Default::default()
    })
    .await;
    let created = h.create("protocol-session").await;
    let session = created["session_id"].as_str().unwrap();
    // Synthetic saved v2/v1 preference; the fixture adapter itself speaks v1.
    let mut config = h.state.store.find_session(session).unwrap().unwrap().config;
    config.protocol = AcpProtocolPreference::V2V1;
    h.state.store.expect_initial_configuration(session, &config).unwrap();
    let change = h
        .rpc(
            "session_config",
            json!({"request_key":"switch-model","session_id":session,"config_id":"model","value":"large"}),
        )
        .await;
    h.done(change["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        h.state.store.find_session(session).unwrap().unwrap().config.protocol,
        AcpProtocolPreference::V2V1
    );
    h.action("session_park", "park-explicit", session).await;
    h.action("session_resume", "resume-explicit", session).await;
    assert_eq!(
        h.state.store.find_session(session).unwrap().unwrap().config.protocol,
        AcpProtocolPreference::V2V1
    );
    h.action("session_park", "park-prompt", session).await;
    let prompt = h
        .rpc(
            "session_prompt",
            json!({"request_key":"resume-prompt","session_id":session,"text":"Continue"}),
        )
        .await;
    h.done(prompt["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        h.state.store.find_session(session).unwrap().unwrap().config.protocol,
        AcpProtocolPreference::V2V1
    );
    h.finish().await;
}

/// Slice 9: `session_read` walks the transcript by entries, newest first
/// across turns, so a turn far past the legacy page's budget is read whole
/// by the same cursor; `before_turn` starts before that turn; `item_id`
/// finds an item wherever its turn is; a cursor from before the index, or
/// from another generation of it, is `resync_required` once; and the
/// capabilities say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_read_walks_a_turn_of_any_length_by_entries() {
    use base64::Engine;
    let h = Harness::new(FakeScript::default()).await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap().to_owned();
    let first = h
        .rpc(
            "session_prompt",
            json!({"request_key":"prompt","session_id":session,"text":"Please work"}),
        )
        .await;
    h.done(first["operation_id"].as_str().unwrap()).await;
    assert_eq!(h.rpc("hennery_capabilities", json!({})).await["history"], "entries");
    // A second turn far past the legacy page's budget, stored as the host's
    // facts are.
    let count = hennery_view::cap::GROUP_MAX_ITEMS + 500;
    {
        let owner = h.state.store.owner_id().to_owned();
        let mut conn = rusqlite::Connection::open(h.dir.path().join("collector.db")).unwrap();
        let tx = conn.transaction().unwrap();
        // Under the root's own id: an update under any other id is a
        // subagent's, whose calls are keyed apart from the turn's.
        let root: String = tx
            .query_row("SELECT agent_session_id FROM sessions WHERE id = ?1", [&session], |r| {
                r.get(0)
            })
            .unwrap();
        let write = |kind: &str, body: Value| {
            tx.execute(
                "INSERT INTO events(session_id, host_seq, kind, body, ts, owner_id)
                 VALUES (?1, NULL, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?4)",
                rusqlite::params![session, kind, body.to_string(), owner],
            )
            .unwrap();
        };
        write(
            "user_turn",
            json!({"turn_id":"t-long","content":[{"type":"text","text":"go"}]}),
        );
        for n in 0..count {
            write(
                "acp_update",
                json!({"kind":"acp_update","indexed":{},"payload":{"sessionId":root,
                    "update":{"sessionUpdate":"tool_call","toolCallId":format!("c{n}"),"title":"Run","status":"completed"}}}),
            );
        }
        tx.commit().unwrap();
    }
    // Newest first, ten at a time, across both turns, to the start.
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut last_cursor = None;
    let mut revision = None;
    loop {
        let mut args = json!({"session_id":session,"max_items":10});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let page = h.read(args).await;
        let items = page["items"].as_array().unwrap();
        assert!(!items.is_empty() && items.len() <= 10, "{page}");
        for item in items {
            assert!(item["entry"].is_i64(), "{item}");
            seen.push((
                item["id"].as_str().unwrap().to_owned(),
                item["kind"].as_str().unwrap().to_owned(),
            ));
        }
        let entries: Vec<i64> = items.iter().map(|i| i["entry"].as_i64().unwrap()).collect();
        assert!(
            entries.windows(2).all(|w| w[0] < w[1]),
            "oldest first within a page: {entries:?}"
        );
        assert_eq!(
            *revision.get_or_insert(page["revision"].as_i64().unwrap()),
            page["revision"]
        );
        match page["next_cursor"].as_str() {
            Some(c) => {
                assert_eq!(page["older"], true);
                last_cursor = Some(c.to_owned());
                cursor = Some(c.to_owned());
            }
            None => {
                assert_eq!(page["older"], false);
                break;
            }
        }
    }
    let tools = seen.iter().filter(|(id, _)| id.starts_with("t-long:tool:")).count();
    assert_eq!(tools, count, "every tool call of the long turn, none elided");
    assert_eq!(seen.iter().filter(|(_, kind)| kind == "user_turn").count(), 2);
    assert!(seen.iter().all(|(_, kind)| kind != "marker"), "nothing elided");
    let mut ids: Vec<&str> = seen.iter().map(|(id, _)| id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), seen.len(), "each entry once");
    // Before the long turn: the first turn alone.
    let earlier = h.read(json!({"session_id":session,"before_turn":"t-long"})).await;
    let early_items = earlier["items"].as_array().unwrap();
    assert!(!early_items.is_empty());
    assert!(early_items.iter().all(|i| i["turn_id"] != "t-long"), "{earlier}");
    assert_eq!(earlier["older"], false);
    // An item of the first turn, found without naming its turn.
    let early = &early_items[0];
    let fragment = h
        .read(json!({"session_id":session,"item_id":early["id"],"version":early["version"]}))
        .await;
    assert_eq!(fragment["item_id"], early["id"]);
    assert_eq!(fragment["entry"], early["entry"]);
    assert_eq!(fragment["next_offset"], Value::Null);
    let whole: Value = serde_json::from_str(fragment["item_json"].as_str().unwrap()).unwrap();
    assert_eq!(whole["id"], early["id"]);
    // A cursor from before the index: resync once, and the read without it works.
    let old = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({"session_id":session,"before_turn":null,"epoch":"e","revision":1,"end":1})).unwrap(),
    );
    assert_eq!(
        h.read_refused(json!({"session_id":session,"cursor":old})).await,
        "resync_required"
    );
    // A cursor of another generation of the index, after it was rebuilt:
    // the read builds the index again first, `index_building` while that
    // takes longer than a read waits, and then refuses the cursor.
    h.state.store.reset_index(&session).unwrap();
    assert_eq!(
        h.read_refused(json!({"session_id":session,"cursor":last_cursor.unwrap()}))
            .await,
        "resync_required"
    );
    let again = h.read(json!({"session_id":session,"max_items":3})).await;
    assert_eq!(again["items"].as_array().unwrap().len(), 3);
    assert_eq!(again["older"], true);
    assert_eq!(again["history"], "entries");
    h.action("session_close", "close", &session).await;
    h.finish().await;
}

/// `session_read` repairs an index that cannot be read back as a page
/// does: reset and built again once, the read served from the rebuilt
/// index; and `index_unavailable`, with no rebuild per request, for an
/// index corrupt even after its rebuild.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_read_repairs_a_corrupt_index_once_as_a_page_does() {
    let h = Harness::new(FakeScript::default()).await;
    let created = h.create("create").await;
    let session = created["session_id"].as_str().unwrap().to_owned();
    let op = h
        .rpc(
            "session_prompt",
            json!({"request_key":"prompt","session_id":session,"text":"Please work"}),
        )
        .await;
    h.done(op["operation_id"].as_str().unwrap()).await;
    let ids = |page: &Value| -> Vec<String> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let page = h.read(json!({"session_id":session})).await;
    assert!(!ids(&page).is_empty());
    let conn = rusqlite::Connection::open(h.dir.path().join("collector.db")).unwrap();
    let generation = || -> i64 {
        conn.query_row(
            "SELECT generation FROM view_index_state WHERE session_id = ?1",
            [&session],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(generation(), 1);
    conn.execute(
        "UPDATE view_index_state SET fold_state = 'garbage' WHERE session_id = ?1",
        [&session],
    )
    .unwrap();
    let repaired = h.read(json!({"session_id":session})).await;
    assert_eq!(ids(&repaired), ids(&page));
    assert_eq!(generation(), 2, "rebuilt once, and served");
    // Corrupt even after its rebuild: every state written is spoiled.
    conn.execute_batch(
        "CREATE TRIGGER spoil_insert AFTER INSERT ON view_index_state BEGIN
             UPDATE view_index_state SET fold_state = 'garbage' WHERE session_id = NEW.session_id; END;
         CREATE TRIGGER spoil_update AFTER UPDATE ON view_index_state BEGIN
             UPDATE view_index_state SET fold_state = 'garbage' WHERE session_id = NEW.session_id; END;
         UPDATE view_index_state SET fold_state = 'garbage';",
    )
    .unwrap();
    for _ in 0..2 {
        assert_eq!(h.read_refused(json!({"session_id":session})).await, "index_unavailable");
        assert_eq!(generation(), 3, "rebuilt once more, not per request");
    }
    h.finish().await;
}

/// The whole way with a real host: the limit ends the client's turn, the
/// collector restarts, the session is parked for being idle, and at the reset
/// it wakes and the client's continuation is sent once, as the client's. It
/// meets the limit again; switched off, the next one is never sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limited_turn_of_a_client_continues_after_the_reset_until_the_hat_is_switched_off() {
    let mut h = Harness::new(FakeScript {
        prompt_error: Some("Usage limit reached. Try again in 5 seconds.".into()),
        ..Default::default()
    })
    .await;
    let hat = h.state.hosts.host("host").unwrap().unwrap().default_hat_id;
    h.state.store.hat_auto_continue(&hat, Some(true)).unwrap();
    let session = h.create("create").await["session_id"].as_str().unwrap().to_owned();
    let args = json!({"request_key":"work","session_id":session,"text":"a long task"});
    let work = h.rpc("session_prompt", args).await;
    let work = h.done(work["operation_id"].as_str().unwrap()).await;
    assert_eq!(work["outcome"], "failed");
    let next = work["result"]["continuation"].clone();
    assert_eq!(next["state"], "queued", "{work}");
    assert!(next["scheduled_at"].is_string(), "{work}");

    h.restart_collector().await;
    h.action("session_park", "park", &session).await;
    // An idle park, which the harness turns off, leaves no hold behind.
    rusqlite::Connection::open(h.dir.path().join("collector.db"))
        .unwrap()
        .execute("UPDATE sessions SET prompt_queue_held=0", [])
        .unwrap();
    assert_eq!(h.log("session/prompt"), 1, "not before the reset");

    let next = h.done(next["operation_id"].as_str().unwrap()).await;
    assert_eq!(next["outcome"], "failed", "{next}");
    assert_eq!(next["result"]["continues"]["operation_id"], work["operation_id"]);
    assert_eq!((h.log("session/load"), h.log("session/prompt")), (1, 2));
    let origin: String = rusqlite::Connection::open(h.dir.path().join("collector.db"))
        .unwrap()
        .query_row(
            "SELECT input_origin FROM turns WHERE turn_id=?1",
            [next["turn_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let origin: Value = serde_json::from_str(&origin).unwrap();
    assert_eq!(origin["kind"], "external_client");

    let third = next["result"]["continuation"].clone();
    assert_eq!(third["state"], "queued", "{next}");
    h.state.store.hat_auto_continue(&hat, Some(false)).unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let args = json!({"operation_id":third["operation_id"]});
    let third = h.rpc("operation_get", args).await;
    assert_eq!(
        (&third["state"], &third["code"]),
        (&json!("cancelled"), &json!("auto_continue_off"))
    );
    assert_eq!(h.log("session/prompt"), 2);
    h.finish().await;
}
