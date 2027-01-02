use super::{intake::*, *};
use futures::{SinkExt, StreamExt};
use hennery_host::identity::HostKey;
use hennery_proto::{
    HELLO_NONCE_HEADER, PROTOCOL_VERSION,
    delegation_host::{CatalogFreshness, ConfigCompleteness, ConfigEvidence, HostCatalog, SecurityClassification},
    frames::{AgentIsolation, Capabilities, Capability, CollectorFrame, HostFrame, Indexed, McpIsolation, SessionBody},
};
use std::{path::Path, time::Duration};
use tokio_tungstenite::tungstenite::Message;

struct WorkerHost {
    task: tokio::task::JoinHandle<()>,
    prompts: tokio::sync::mpsc::UnboundedReceiver<String>,
}

impl Drop for WorkerHost {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn ready(f: &Fixture, root: &Path) -> WorkerHost {
    let seed: [u8; 32] = hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
        .unwrap()
        .try_into()
        .unwrap();
    let (mut ws, response) =
        tokio_tungstenite::connect_async(format!("{}/api/hosts/ws", f.base.replacen("http://", "ws://", 1)))
            .await
            .unwrap();
    let nonce = hex::decode(response.headers()[HELLO_NONCE_HEADER].to_str().unwrap()).unwrap();
    let hello = HostFrame::Hello {
        runtime_profiles: Default::default(),
        protocol_version: PROTOCOL_VERSION.into(),
        host_version: "test".into(),
        host_id: "host".into(),
        proof: HostKey::from_seed(seed).sign_hello(&nonce, "host", PROTOCOL_VERSION),
        capabilities: Capabilities(vec![
            Capability::ResolvePath,
            Capability::CatalogProbe,
            Capability::DelegationConfig,
            Capability::OperatorResume,
            Capability::McpServers,
        ]),
        workspace_roots: vec![root.to_string_lossy().into_owned()],
        attached_sessions: vec![],
        mcp_isolation: AgentIsolation([("claude".into(), McpIsolation::ClaudeStrict)].into()),
    };
    ws.send(Message::text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();
    let ack = ws.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(matches!(
        serde_json::from_str::<CollectorFrame>(&ack).unwrap(),
        CollectorFrame::HelloAck { .. }
    ));
    ws.send(Message::text(
        serde_json::to_string(&HostFrame::ResendComplete).unwrap(),
    ))
    .await
    .unwrap();
    let (record, prompts) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let mut tokens = std::collections::HashMap::<String, String>::new();
        let mut seq = std::collections::HashMap::<String, u64>::new();
        while let Some(Ok(message)) = ws.next().await {
            let Message::Text(line) = message else { continue };
            let frame = serde_json::from_str::<CollectorFrame>(&line).unwrap();
            let reply = match frame {
                CollectorFrame::ResolvePath { request_id, path } => HostFrame::ResolvedPath {
                    request_id,
                    canonical: path,
                    exists: true,
                    is_dir: true,
                },
                CollectorFrame::ProbeCatalog { request_id, .. } => HostFrame::Catalog {
                    request_id,
                    catalog: HostCatalog {
                        agent: "claude".into(),
                        adapter_revision: "fixture".into(),
                        config_options: vec![],
                        defaults: Default::default(),
                        security: SecurityClassification {
                            known: true,
                            axes: Default::default(),
                        },
                        freshness: CatalogFreshness::Fresh,
                        saved_at: None,
                    },
                },
                CollectorFrame::DelegatedAttach {
                    session_id,
                    request_id,
                    attach_generation,
                    config,
                    mcp,
                    ..
                } => {
                    let token = mcp
                        .mcp_servers
                        .into_iter()
                        .find_map(|server| match server {
                            hennery_proto::frames::McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                                Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
                            }
                            _ => None,
                        })
                        .expect("Work session receives a native Work token");
                    tokens.insert(session_id.clone(), token);
                    seq.insert(session_id.clone(), 1);
                    HostFrame::Session {
                        session_id,
                        seq: 1,
                        body: SessionBody::SessionStarted {
                            request_id,
                            agent_session_id: "scripted worker".into(),
                            agent_home: None,
                            indexed: Indexed {
                                config_evidence: Some(Box::new(ConfigEvidence {
                                    attach_generation,
                                    config_revision: 1,
                                    completeness: ConfigCompleteness::Complete,
                                    actual: config,
                                })),
                                ..Default::default()
                            },
                        },
                    }
                }
                CollectorFrame::DelegatedPrompt {
                    session_id,
                    request_id,
                    turn_id,
                    ..
                }
                | CollectorFrame::Prompt {
                    session_id,
                    request_id,
                    turn_id,
                    ..
                } => {
                    record.send(tokens[&session_id].clone()).unwrap();
                    let seq = seq.get_mut(&session_id).unwrap();
                    *seq += 1;
                    HostFrame::Session {
                        session_id,
                        seq: *seq,
                        body: SessionBody::TurnStarted { request_id, turn_id },
                    }
                }
                CollectorFrame::CloseSession { session_id, .. } => {
                    let seq = seq.get_mut(&session_id).unwrap();
                    *seq += 1;
                    HostFrame::Session {
                        session_id,
                        seq: *seq,
                        body: SessionBody::SessionClosed,
                    }
                }
                _ => continue,
            };
            ws.send(Message::text(serde_json::to_string(&reply).unwrap()))
                .await
                .unwrap();
        }
    });
    tokio::time::timeout(Duration::from_secs(8), async {
        while !f.state.hub.is_ready("host") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("authenticated fixture host reconnected");
    WorkerHost { task, prompts }
}

async fn runner(f: &Fixture, enabled: bool) -> std::path::PathBuf {
    let root = f._dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let response = f
        .operator
        .put(format!("{}/api/hats/{}/work/runner?project=A", f.base, f.hat))
        .json(&json!({"revision":0,"host_id":"host","agent":"claude","cwd":root,"enabled":enabled,"concurrency":1}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    root
}

async fn initialize(f: &Fixture, client: &Reader) {
    let endpoint = format!("{}/mcp/external/hennery", f.base);
    let response: Value = f
        .http
        .post(&endpoint)
        .bearer_auth(&client.token)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"Work OAuth fixture","version":"1"}
        }}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(
        f.http
            .post(&endpoint)
            .bearer_auth(&client.token)
            .header("accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap()
            .status(),
        202
    );
}

async fn ticket(f: &Fixture, client: &Reader, project: &Value, key: &str) -> Value {
    data(
        f.rpc(
            &client.token,
            "work_list_tickets",
            json!({"project_id":project["project_id"],"external_key":key}),
        )
        .await,
    )["tickets"][0]
        .clone()
}

async fn attempts(f: &Fixture, client: &Reader, project: &Value, id: &Value) -> Value {
    data(
        f.rpc(
            &client.token,
            "work_list_attempts",
            json!({"project_id":project["project_id"],"ticket_id":id}),
        )
        .await,
    )["attempts"]
        .clone()
}

fn request(project: &Value, ticket: &Value, key: &str) -> Value {
    command(
        project,
        "run",
        key,
        json!({"ticket_id":ticket["ticket_id"],"expected_version":ticket["projection"]["ticket_version"]}),
    )
}

fn assert_unchanged(current: &Value, before: &Value) {
    assert_eq!(current["status"], before["status"]);
    assert_eq!(
        current["projection"]["ticket_version"],
        before["projection"]["ticket_version"]
    );
}

async fn seed(f: &Fixture, client: &Reader, project: &Value) {
    let mut rows: Vec<_> = (0..42)
        .map(|i| json!({"external_key":format!("T{i}"),"title":format!("Synthetic task {i}")}))
        .collect();
    rows[2]["manual_gate"] = json!(true);
    rows[3]["dependencies"] = json!([{"key":"T2"}]);
    rows[4]["dependencies"] = json!([{"key":"T0"}]);
    rows[0]["criteria"] = json!([{"text":"Record the selected option"}]);
    data(
        f.rpc(
            &client.token,
            "work_import",
            command(project, "intake", "paused-plan", json!({"tickets":rows})),
        )
        .await,
    );
}

async fn wait_attempt(f: &Fixture, client: &Reader, project: &Value, id: &Value, generation: i64, phase: &str) {
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            if attempts(f, client, project, id).await[0]
                .as_object()
                .is_some_and(|a| a["generation"] == generation && a["phase"] == phase)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "generation {generation} did not reach phase {phase}: {}",
            diagnostic(f, id)
        )
    });
}

fn diagnostic(f: &Fixture, id: &Value) -> String {
    db(f).query_row(
        "SELECT json_object('phase',a.phase,'life',s.lifecycle,'status',t.status,'next_action',json_extract(t.body,'$.next_action'),
                            'operation',o.state,'code',o.code,'configuration',s.configuration_error)
         FROM work_attempts a JOIN work_tickets t ON t.id=a.ticket_id
         LEFT JOIN sessions s ON s.id=a.session_id
         LEFT JOIN session_operations o ON o.operation_id=a.session_id
         WHERE a.ticket_id=?1 ORDER BY a.generation DESC LIMIT 1",
        [id.as_str().unwrap()], |r| r.get(0),
    ).unwrap()
}

async fn worker_request(f: &Fixture, token: &str, name: &str, args: Value) -> Value {
    let body: Value = f
        .http
        .post(format!("{}/mcp/builtin/work", f.base))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["result"]["isError"], false, "{body}");
    body["result"]["structuredContent"].clone()
}

#[tokio::test]
async fn oauth_work_run_and_answer_follow_one_real_worker_with_autostart_off_or_on() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_max_level(tracing::Level::WARN)
        .try_init();
    for auto in [false, true] {
        let f = Fixture::with_work_bridge().await;
        let root = runner(&f, auto).await;
        let client = Reader::scoped(&f, root.to_str().unwrap()).await;
        initialize(&f, &client).await;
        let project = client.grant(&f, 0, &["intake", "answer"]).await;
        seed(&f, &client, &project).await;
        let selected = ticket(&f, &client, &project, "T0").await;
        assert_eq!(selected["status"], "paused");
        assert!(
            !catalogue(&f, &client.token)
                .await
                .contains(&"work_run_ticket".to_string())
        );
        let project = client.change(&f, 0, "run", true).await;
        let names = catalogue(&f, &client.token).await;
        assert!(names.iter().any(|name| name == "work_run_ticket"));
        assert!(
            names
                .iter()
                .all(|name| !matches!(name.as_str(), "work_go" | "work_stop_ticket" | "session_answer"))
        );
        let run = request(&project, &selected, "selected");
        denied(
            f.rpc(&client.token, "work_run_ticket", run.clone()).await,
            "host_offline",
        );
        assert_unchanged(&ticket(&f, &client, &project, "T0").await, &selected);
        let mut host = ready(&f, &root).await;
        // The linked-intake schema is an independent component. Reserve a
        // fixture origin without granting the OAuth client source authority.
        let linked = ticket(&f, &client, &project, "T5").await;
        {
            let db = db(&f);
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS work_origins (
                owner_id TEXT, hat_id TEXT, project TEXT, ticket_id TEXT, identity TEXT, url TEXT,
                contract TEXT, baseline TEXT, latest TEXT, summary TEXT
            )",
            )
            .unwrap();
            db.execute("INSERT INTO work_origins(owner_id,hat_id,project,ticket_id,identity,url,contract,baseline,latest,summary)
                        VALUES(?1,?2,'A',?3,'fixture-origin','https://example.test/fixture','{}','{}','{}','{}')",
                params![f.state.store.owner_id(), f.hat, linked["ticket_id"].as_str().unwrap()]).unwrap();
        }
        denied(
            f.rpc(
                &client.token,
                "work_run_ticket",
                request(&project, &linked, "linked-ticket"),
            )
            .await,
            "work_linked_run_requires_operator",
        );
        assert_unchanged(&ticket(&f, &client, &project, "T5").await, &linked);
        for (key, error) in [("T2", "work_manual_gate"), ("T3", "work_manual_prerequisites")] {
            let blocked = ticket(&f, &client, &project, key).await;
            denied(
                f.rpc(&client.token, "work_run_ticket", request(&project, &blocked, key))
                    .await,
                error,
            );
        }
        let outsider = Reader::new(&f).await;
        let outside_grant = outsider.grant(&f, 0, &["run"]).await;
        denied(
            f.rpc(
                &outsider.token,
                "work_run_ticket",
                request(&outside_grant, &selected, "wrong-root"),
            )
            .await,
            "not_found",
        );
        let (one, two) = tokio::join!(
            f.rpc(&client.token, "work_run_ticket", run.clone()),
            f.rpc(&client.token, "work_run_ticket", run)
        );
        let receipt = data(one);
        assert_eq!(receipt, data(two));
        assert_eq!(receipt["outcome"]["generation"], 1);
        assert_eq!(
            receipt,
            data(
                f.rpc(
                    &client.token,
                    "work_operation_get",
                    json!({"project_id":project["project_id"],"operation_id":receipt["operation_id"]})
                )
                .await
            )
        );
        let sibling = ticket(&f, &client, &project, "T1").await;
        denied(
            f.rpc(&client.token, "work_run_ticket", request(&project, &sibling, "busy"))
                .await,
            "work_run_unavailable",
        );
        assert_unchanged(&ticket(&f, &client, &project, "T1").await, &sibling);

        hennery_sessions::work_runner::start(&f.state);
        let id = &selected["ticket_id"];
        wait_attempt(&f, &client, &project, id, 1, "running").await;
        let token = tokio::time::timeout(Duration::from_secs(5), host.prompts.recv())
            .await
            .unwrap()
            .unwrap();
        let current = worker_request(&f, &token, "work_current", json!({})).await;
        assert_eq!(current["ticket"]["id"], *id);
        worker_request(&f, &token, "work_report", json!({"outcome":"ask","note":"Which synthetic option should this ticket use?", "expected_version":current["ticket"]["version"],"request_key":"ask"})).await;
        let question = data(
            f.rpc(
                &client.token,
                "work_get_question",
                json!({"project_id":project["project_id"],"ticket_id":id}),
            )
            .await,
        )["question"]
            .clone();
        assert_eq!(question["generation"], 1);
        assert_eq!(question["text"], "Which synthetic option should this ticket use?");
        let answer = json!({"project_id":project["project_id"],"binding":project["binding"],
            "capability_id":project["permissions"]["answer"],"ticket_id":id,"decision_id":question["decision_id"],
            "expected_version":question["version"],"generation":question["generation"],"request_key":"same-answer","answer":"Use the first synthetic option."});
        let (one, two) = tokio::join!(
            f.rpc(&client.token, "work_answer", answer.clone()),
            f.rpc(&client.token, "work_answer", answer)
        );
        assert_eq!(data(one), data(two));
        if !auto {
            wait_attempt(&f, &client, &project, id, 1, "stopped").await;
            let queued = ticket(&f, &client, &project, "T0").await;
            assert_eq!(queued["status"], "queued");
            assert_eq!(attempts(&f, &client, &project, id).await.as_array().unwrap().len(), 1);
            data(
                f.rpc(
                    &client.token,
                    "work_run_ticket",
                    request(&project, &queued, "continuation"),
                )
                .await,
            );
        }
        wait_attempt(&f, &client, &project, id, 2, "running").await;
        assert_eq!(attempts(&f, &client, &project, id).await.as_array().unwrap().len(), 2);
        let token = tokio::time::timeout(Duration::from_secs(5), host.prompts.recv())
            .await
            .unwrap()
            .unwrap();
        let continued = worker_request(&f, &token, "work_current", json!({})).await;
        assert_eq!(continued["operator_answers"], json!([]));
        assert_eq!(continued["delegated_answers"].as_array().unwrap().len(), 1);
        assert!(
            continued["delegated_answers"][0]["answer"]
                .as_str()
                .unwrap()
                .contains("Use the first synthetic option.")
        );
        worker_request(
            &f,
            &token,
            "work_report",
            json!({"outcome":"done","note":"Synthetic completion", "result":"Option one recorded.",
            "criteria":[{"text":"Record the selected option","evidence":"Option one recorded and checked."}],
            "expected_version":continued["ticket"]["version"],"request_key":"finish"}),
        )
        .await;
        let complete = data(
            f.rpc(
                &client.token,
                "work_get_ticket",
                json!({"project_id":project["project_id"],"ticket_id":id}),
            )
            .await,
        );
        assert_eq!(complete["status"], "done");
        assert_eq!(complete["criteria"][0]["evidence"], "Option one recorded and checked.");
        let dependent = ticket(&f, &client, &project, "T4").await;
        let dependent = data(
            f.rpc(
                &client.token,
                "work_get_ticket",
                json!({"project_id":project["project_id"],"ticket_id":dependent["ticket_id"]}),
            )
            .await,
        );
        assert_eq!(dependent["status"], "paused");
        assert_eq!(
            dependent["dependencies"],
            json!([{"ticket_id":id,"external_key":"T0","status":"done"}])
        );
        assert_unchanged(&ticket(&f, &client, &project, "T1").await, &sibling);
        let all = data(
            f.rpc(
                &client.token,
                "work_list_tickets",
                json!({"project_id":project["project_id"],"limit":50}),
            )
            .await,
        );
        assert_eq!(
            all["tickets"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["status"] == "paused")
                .count(),
            41
        );
    }
}

#[tokio::test]
async fn revoked_external_run_cannot_reach_the_worker_during_handoff() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_max_level(tracing::Level::WARN)
        .try_init();
    let f = Fixture::with_work_bridge().await;
    let root = runner(&f, true).await;
    let client = Reader::scoped(&f, root.to_str().unwrap()).await;
    let project = client.grant(&f, 0, &["intake", "run"]).await;
    seed(&f, &client, &project).await;
    let mut host = ready(&f, &root).await;
    let selected = ticket(&f, &client, &project, "T0").await;
    let run = request(&project, &selected, "revoke");
    data(f.rpc(&client.token, "work_run_ticket", run.clone()).await);
    client.change(&f, 0, "run", false).await;
    assert_eq!(
        f.rpc(&client.token, "work_run_ticket", run.clone()).await["error"]["message"],
        "unknown_tool"
    );
    client.change(&f, 0, "run", true).await;
    denied(f.rpc(&client.token, "work_run_ticket", run).await, "not_found");
    hennery_sessions::work_runner::start(&f.state);
    tokio::time::timeout(Duration::from_secs(20), async {
        while ticket(&f, &client, &project, "T0").await["status"] != "blocked" {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "revoked reservation was not blocked: {}",
            diagnostic(&f, &selected["ticket_id"])
        )
    });
    assert!(host.prompts.try_recv().is_err());
    assert_eq!(ticket(&f, &client, &project, "T1").await["status"], "paused");
}
