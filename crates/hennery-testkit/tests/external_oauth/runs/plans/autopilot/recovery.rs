//! Kill a real collector process at protocol boundaries. Only the synthetic
//! host lives across restarts. It owns the mailbox and replays its outbox.
use super::*;
use hennery_proto::frames::AttachedSession;
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
};
const CHILD: &str = "TEST_WORK_RECOVERY_CHILD";

async fn serve_child() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .try_init();
    let mut path = String::new();
    std::io::stdin().read_to_string(&mut path).unwrap();
    let dir = Path::new(&path);
    let path = dir.join("test.db");
    assert!(path.exists());
    let hosts = Hosts::open(&path).unwrap();
    let state = AppState::new(Store::open(&path).unwrap(), hosts, Operator::open(&path).unwrap());
    let router = fixture_router(&state, &path, None, true)
        .layer(axum::middleware::from_fn(
            hennery_kernel::client_address::resolve_request,
        ))
        .layer(axum::Extension(hennery_kernel::client_address::ProxyPolicy::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    hennery_sessions::offline::after_startup(&state);
    hennery_sessions::work_runner::start(&state);
    hennery_sessions::delegation_worker::after_startup(&state);
    std::fs::write(dir.join("starting"), listener.local_addr().unwrap().to_string()).unwrap();
    std::fs::rename(dir.join("starting"), dir.join("listening")).unwrap();
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .unwrap();
}

struct Collector(Child);
impl Drop for Collector {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn boot(f: &mut Fixture) -> Collector {
    f.task.abort();
    let path = f._dir.path().join("listening");
    let _ = std::fs::remove_file(&path);
    let mut child = Collector(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "work::runs::plans::autopilot::recovery::collector_loss_at_handoff",
                "--nocapture",
            ])
            .env(CHILD, "yes")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    child
        .0
        .stdin
        .take()
        .unwrap()
        .write_all(f._dir.path().to_str().unwrap().as_bytes())
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !path.exists() {
            assert!(child.0.try_wait().unwrap().is_none(), "collector exited");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    f.base = format!("http://{}", std::fs::read_to_string(path).unwrap());
    child
}

async fn next(ws: &mut Socket, pause_catalog: bool) -> CollectorFrame {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Message::Text(line) = ws.next().await.unwrap().unwrap() {
                let frame: CollectorFrame = serde_json::from_str(&line).unwrap();
                match frame {
                    CollectorFrame::ResolvePath { request_id, path } => {
                        send_host(
                            ws,
                            HostFrame::ResolvedPath {
                                request_id,
                                canonical: path,
                                exists: true,
                                is_dir: true,
                            },
                        )
                        .await
                    }
                    CollectorFrame::ProbeCatalog { request_id, .. } if !pause_catalog => {
                        send_host(ws, catalog(request_id)).await;
                    }
                    CollectorFrame::ProbeCatalog { .. }
                    | CollectorFrame::DelegatedAttach { .. }
                    | CollectorFrame::DelegatedPrompt { .. }
                    | CollectorFrame::Prompt { .. }
                    | CollectorFrame::CloseSession { .. } => return frame,
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("host did not receive expected frame")
}

async fn prompt(ws: &mut Socket, session: &str) -> (String, String) {
    match next(ws, false).await {
        CollectorFrame::DelegatedPrompt {
            session_id,
            turn_id,
            request_id,
            ..
        }
        | CollectorFrame::Prompt {
            session_id,
            turn_id,
            request_id,
            ..
        } => {
            assert_eq!(session_id, session);
            (turn_id, request_id)
        }
        _ => panic!("expected prompt for the existing reservation"),
    }
}

fn one(f: &Fixture) -> String {
    assert_eq!(counts(f).1, 1);
    db(f)
        .query_row("SELECT session_id FROM work_attempts WHERE generation=1", [], |row| {
            row.get(0)
        })
        .unwrap()
}

async fn wait_for(f: &Fixture, sql: &str) {
    tokio::time::timeout(Duration::from_secs(18), async {
        while !db(f).query_row(sql, [], |r| r.get::<_, bool>(0)).unwrap() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing durable state {sql}"));
}

#[tokio::test]
async fn collector_loss_at_handoff() {
    if std::env::var_os(CHILD).is_some() {
        return serve_child().await;
    }
    let mut f = Fixture::with_work_bridge().await;
    let root = runner(&f, true).await;
    std::fs::write(root.join("dirty"), "preserve").unwrap();
    batch(&f).await;
    command(&f, &start(&read(&f).await, 1), 200).await;

    // Release the setup server's database writer before launching a second process.
    f.task.abort();
    let _ = (&mut f.task).await;
    f.state.shutdown.cancel();
    f.state = AppState::new(
        Store::open_in_memory().unwrap(),
        Hosts::open_in_memory().unwrap(),
        Operator::open_in_memory().unwrap(),
    );
    let first = boot(&mut f).await;
    let mut ws = handshake(&f, &root, vec![], true).await;
    send_host(&mut ws, HostFrame::ResendComplete).await;
    assert!(matches!(next(&mut ws, true).await, CollectorFrame::ProbeCatalog { .. }));
    let session = one(&f);
    drop(first);

    let second = boot(&mut f).await;
    let mut ws = handshake(&f, &root, vec![], true).await;
    send_host(&mut ws, HostFrame::ResendComplete).await;
    let CollectorFrame::DelegatedAttach {
        session_id,
        request_id,
        attach_generation,
        config,
        mcp,
        ..
    } = next(&mut ws, false).await
    else {
        panic!("expected attach")
    };
    assert_eq!(session_id, session);
    let token = mcp
        .mcp_servers
        .into_iter()
        .find_map(|s| match s {
            hennery_proto::frames::McpServer::Http { name, headers, .. } if name == "hennery_work" => {
                Some(headers[0].value.strip_prefix("Bearer ").unwrap().to_owned())
            }
            _ => None,
        })
        .unwrap();
    send_host(
        &mut ws,
        HostFrame::Session {
            session_id,
            seq: 1,
            body: SessionBody::SessionStarted {
                request_id,
                agent_session_id: "worker".into(),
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
        },
    )
    .await;
    // The first envelope is lost before mailbox admission.
    let (lost, _) = prompt(&mut ws, &session).await;
    drop(second);

    let third = boot(&mut f).await;
    let mut attached = AttachedSession {
        session_id: session.clone(),
        last_seq: 1,
        open_turn_id: None,
        ending: None,
    };
    let mut ws = handshake(&f, &root, vec![attached.clone()], true).await;
    send_host(&mut ws, HostFrame::ResendComplete).await;
    let (turn, request) = prompt(&mut ws, &session).await;
    assert_ne!(lost, turn);
    assert_eq!(one(&f), session);
    // Mailbox admission happened, but TurnStarted has not yet reached the collector.
    attached.open_turn_id = Some(turn.clone());
    drop(third);

    let fourth = boot(&mut f).await;
    let mut ws = handshake(&f, &root, vec![attached.clone()], true).await;
    send_host(&mut ws, HostFrame::ResendComplete).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(1100), next(&mut ws, false))
            .await
            .is_err()
    );
    let started = || HostFrame::Session {
        session_id: session.clone(),
        seq: 2,
        body: SessionBody::TurnStarted {
            request_id: request.clone(),
            turn_id: turn.clone(),
        },
    };
    send_host(&mut ws, started()).await;
    wait_for(&f, "SELECT count(*)=1 FROM turns WHERE state='started'").await;
    let current = worker_request(&f, &token, "work_current", json!({})).await;
    let report = json!({"request_key":"saved","expected_version":current["ticket"]["version"],"outcome":"checkpoint","note":"Fixture checkpoint"});
    let saved = worker_request(&f, &token, "work_report", report.clone()).await;
    drop(fourth);

    let fifth = boot(&mut f).await;
    attached.last_seq = 2;
    let mut ws = handshake(&f, &root, vec![attached.clone()], true).await;
    send_host(&mut ws, started()).await;
    send_host(&mut ws, HostFrame::ResendComplete).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(1100), next(&mut ws, false))
            .await
            .is_err()
    );
    assert_eq!(saved, worker_request(&f, &token, "work_report", report).await);
    assert_eq!(one(&f), session);
    assert_eq!(read(&f).await["run"]["used"], 1);
    assert_eq!(
        db(&f)
            .query_row(
                "SELECT count(*) FROM turns WHERE state='not_delivered' AND queue_retry_released=1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    let intent = worker_request(&f,&token,"work_report",json!({"outcome":"effect_started","note":"Fixture operation pending","request_key":"begin","expected_version":saved["version"]})).await;
    assert_eq!(toggle(&f, 0, true, "drain", 200).await["pending_effects"], 1);
    // A provider receipt reached the worker. Lose the response after commit.
    let proof = json!({"outcome":"effect_resolved","note":"Verified synthetic receipt 42","request_key":"receipt","expected_version":intent["version"]});
    let receipt = worker_request(&f, &token, "work_report", proof.clone()).await;
    drop(fifth);
    let _sixth = boot(&mut f).await;
    let mut ws = handshake(&f, &root, vec![attached], true).await;
    send_host(&mut ws, HostFrame::ResendComplete).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(1000), next(&mut ws, false))
            .await
            .is_err()
    );
    let status = gate(&f).await;
    assert_eq!(status["draining"], true);
    assert_eq!(status["pending_effects"], 0);
    assert_eq!(status["rollout_ready"], false);
    assert_eq!(receipt, worker_request(&f, &token, "work_report", proof).await);
    assert_eq!(one(&f), session);
    assert_eq!(std::fs::read_to_string(root.join("dirty")).unwrap(), "preserve");
}

async fn gate(f: &Fixture) -> Value {
    let res = f
        .operator
        .get(format!("{}/api/work/maintenance", f.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    res.json().await.unwrap()
}
async fn toggle(f: &Fixture, revision: i64, draining: bool, key: &str, expected: u16) -> Value {
    let res = f
        .operator
        .post(format!("{}/api/work/maintenance", f.base))
        .json(&json!({
            "expected_revision":revision,"draining":draining,"request_key":key
        }))
        .send()
        .await
        .unwrap();
    let code = res.status();
    let value = res.json::<Value>().await.unwrap();
    assert_eq!(code, expected, "{value}");
    value
}

#[tokio::test]
async fn maintenance_wins_a_catalog_race_without_granting_a_client_resume() {
    let f = Fixture::with_work_bridge().await;
    let root = runner(&f, true).await;
    let client = Reader::scoped(&f, root.to_str().unwrap()).await;
    initialize(&f, &client).await;
    let project = client.grant(&f, 0, &["run"]).await;
    batch(&f).await;
    let review = read(&f).await;
    let cmd = start(&review, 4);
    let mut ws = handshake(&f, &root, vec![], true).await;
    send_host(&mut ws, HostFrame::ResendComplete).await;
    command(&f, &cmd, 200).await;
    hennery_sessions::work_runner::start(&f.state);
    let CollectorFrame::ProbeCatalog { request_id, .. } = next(&mut ws, true).await else {
        panic!("expected preflight")
    };
    let (a, b) = tokio::join!(toggle(&f, 0, true, "drain", 200), toggle(&f, 0, true, "drain", 200));
    assert_eq!(a["revision"], 1);
    assert_eq!(b["revision"], 1);
    toggle(&f, 0, false, "stale", 409).await;
    send_host(&mut ws, catalog(request_id)).await;
    wait_for(&f, "SELECT count(*)=1 FROM work_attempts WHERE phase='stopped'").await;
    assert_eq!(gate(&f).await["rollout_ready"], true);
    assert_eq!(read(&f).await["run"]["occupied"], 0);
    assert_eq!(counts(&f).1, 1);
    assert_eq!(
        db(&f)
            .query_row("SELECT count(*) FROM work_tickets WHERE status='paused'", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        42
    );
    let target = ticket(&f, &client, &project, "SIM-B").await;
    denied(
        f.rpc(&client.token, "work_run_ticket", request(&project, &target, "client"))
            .await,
        "work_draining",
    );
    let res = f
        .http
        .post(format!("{}/api/work/maintenance", f.base))
        .bearer_auth(&client.token)
        .json(&json!({"draining":false,"expected_revision":1,"request_key":"fake"}))
        .send()
        .await
        .unwrap();
    assert!(!res.status().is_success());
    assert_eq!(gate(&f).await["draining"], true);
    assert!(
        tokio::time::timeout(Duration::from_millis(900), next(&mut ws, false))
            .await
            .is_err()
    );
    toggle(&f, 1, false, "resume", 200).await;
    toggle(&f, 0, true, "drain", 409).await;
    assert_eq!(gate(&f).await["draining"], false);
    assert_eq!(read(&f).await["run"]["stopped"], "ticket_changed");
}

#[tokio::test]
async fn long_disconnect_holds_one_stop_verification_and_prevents_rollout_until_confirmed() {
    let f = Fixture::with_work_bridge().await;
    let root = runner(&f, true).await;
    let mut host = ready(&f, &root).await;
    batch(&f).await;
    command(&f, &start(&read(&f).await, 4), 200).await;
    hennery_sessions::work_runner::start(&f.state);
    let token = tokio::time::timeout(Duration::from_secs(22), host.prompts.recv())
        .await
        .unwrap()
        .unwrap();
    let current = worker_request(&f, &token, "work_current", json!({})).await;
    let id = current["ticket"]["id"].as_str().unwrap();
    wait_for(&f, "SELECT count(*)=1 FROM work_attempts WHERE phase='running'").await;
    drop(host);
    wait_for(
        &f,
        "SELECT count(*)=1 FROM work_attempts WHERE unreachable_since IS NOT NULL",
    )
    .await;
    // Only advance persisted deadlines in this temporary database.
    db(&f)
        .execute("UPDATE work_attempts SET unreachable_since=unixepoch()-301", [])
        .unwrap();
    wait_for(&f, "SELECT count(*)=1 FROM work_attempts WHERE phase='stopping'").await;
    let view = toggle(&f, 0, true, "drain", 200).await;
    assert_eq!(view["verify_stop"], 0);
    assert_eq!(view["rollout_ready"], false);
    assert_eq!(read(&f).await["run"]["occupied"], 1);
    db(&f)
        .execute("UPDATE work_attempts SET stopping_since=unixepoch()-181", [])
        .unwrap();
    wait_for(&f, "SELECT count(*)=1 FROM work_tickets WHERE status='blocked'").await;
    let api = format!("{}/api/hats/{}/work/tickets/{id}", f.base, f.hat);
    let execution: Value = f
        .operator
        .get(format!("{api}/execution"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(execution["stop_verification"]["generation"], 1);
    assert_eq!(gate(&f).await["verify_stop"], 1);
    toggle(&f, 1, false, "early", 409).await;
    let version: i64 = db(&f)
        .query_row("SELECT version FROM work_tickets WHERE id=?1", [id], |r| r.get(0))
        .unwrap();
    for generation in [2, 1, 1] {
        let res = f
            .operator
            .post(format!("{api}/confirm-stop"))
            .json(&json!({"generation":generation,"expected_version":version,
            "confirmed":true,"request_key":"verified","evidence":"Synthetic host has exited"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), if generation == 1 { 200 } else { 409 });
    }
    let final_state = gate(&f).await;
    assert_eq!(final_state["rollout_ready"], true, "{final_state}");
    assert_eq!(final_state["queued"], 1);
    let mut host = ready(&f, &root).await;
    assert!(
        tokio::time::timeout(Duration::from_secs(6), host.prompts.recv())
            .await
            .is_err()
    );
    assert_eq!(counts(&f).1, 1);
    assert_eq!(read(&f).await["run"]["occupied"], 0);
    toggle(&f, 1, false, "resume", 200).await;
    let next = tokio::time::timeout(Duration::from_secs(18), host.prompts.recv())
        .await
        .unwrap()
        .unwrap();
    let resumed = worker_request(&f, &next, "work_current", json!({})).await;
    assert_eq!(resumed["ticket"]["id"], id);
    assert_eq!(resumed["admission"]["generation"], 2);
    assert_eq!(counts(&f).1, 2);
}

fn catalog(request_id: String) -> HostFrame {
    HostFrame::Catalog {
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
    }
}

#[tokio::test]
async fn maintenance_fences_manual_and_autopilot_admission_and_invalidates_old_reviews() {
    let f = Fixture::new(None).await;
    runner(&f, true).await;
    let receipt = batch(&f).await;
    let id = receipt["ticket_ids"]["SIM-A"].as_str().unwrap();
    let review = read(&f).await;
    let cmd = start(&review, 4);
    let status = toggle(&f, 0, true, "begin", 200).await;
    assert_eq!(status["rollout_ready"], true);
    assert_eq!(command(&f, &cmd, 409).await["code"], "work_draining");
    let res = f
        .operator
        .post(format!("{}/api/hats/{}/work/tickets/{id}/run", f.base, f.hat))
        .json(&json!({"expected_version":1,"runner_revision":1,"request_key":"run"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 409);
    assert_eq!(res.json::<Value>().await.unwrap()["code"], "work_draining");
    toggle(&f, 1, false, "end", 200).await;
    command(&f, &cmd, 409).await;
    assert_eq!(counts(&f).1, 0);
    command(&f, &start(&read(&f).await, 4), 200).await;
}
