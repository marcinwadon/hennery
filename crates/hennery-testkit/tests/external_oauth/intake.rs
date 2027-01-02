use super::*;

pub(super) struct Reader {
    pub(super) token: String,
    pub(super) path: String,
}
impl Reader {
    pub(super) async fn new(f: &Fixture) -> Self {
        Self::scoped(f, "/project").await
    }
    pub(super) async fn scoped(f: &Fixture, root: &str) -> Self {
        let (_, token) = access_from(f, root).await;
        let token = token["access_token"].as_str().unwrap().to_owned();
        let info = data(f.rpc(&token, "hennery_capabilities", json!({})).await);
        let path = format!(
            "{}/api/external-clients/{}/work",
            f.base,
            info["client_id"].as_str().unwrap()
        );
        Self { token, path }
    }
    pub(super) async fn projects(&self, f: &Fixture) -> Vec<Value> {
        f.operator.get(&self.path).send().await.unwrap().json().await.unwrap()
    }
    pub(super) async fn change(&self, f: &Fixture, index: usize, cap: &str, allow: bool) -> Value {
        let row = &self.projects(f).await[index];
        let mut input = json!({"project_id":row["project_id"],"binding":row["binding"],"revision":row["revision"],"consent_id":row["consent_id"],"allow":allow});
        if cap != "read" {
            input["capability"] = cap.into();
        }
        let response = f.operator.post(&self.path).json(&input).send().await.unwrap();
        assert_eq!(response.status(), 200, "{input}");
        let updated = response.json::<Vec<Value>>().await.unwrap();
        assert_eq!(
            f.operator.post(&self.path).json(&input).send().await.unwrap().status(),
            409
        );
        updated[index].clone()
    }
    pub(super) async fn grant(&self, f: &Fixture, index: usize, permissions: &[&str]) -> Value {
        self.change(f, index, "read", true).await;
        for cap in permissions {
            self.change(f, index, cap, true).await;
        }
        let caps = data(f.rpc(&self.token, "work_capabilities", json!({})).await);
        assert_eq!(caps["max_request_bytes"], 65536);
        assert_eq!(caps["staged_upload"], false);
        let row = &self.projects(f).await[index];
        caps["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["project_id"] == row["project_id"])
            .unwrap()
            .clone()
    }
    async fn poll(&self, f: &Fixture, p: &Value, after: &Value) -> Value {
        f.rpc(
            &self.token,
            "work_changes",
            json!({"project_id":p["project_id"],"after":after,"limit":50}),
        )
        .await
    }
    async fn snapshot(&self, f: &Fixture, p: &Value) -> Value {
        let page = data(
            f.rpc(
                &self.token,
                "work_list_tickets",
                json!({"project_id":p["project_id"],"limit":1}),
            )
            .await,
        );
        assert!(page["snapshot_cursor"].is_string());
        page["snapshot_cursor"].clone()
    }
}

pub(super) fn db(f: &Fixture) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(f._dir.path().join("test.db")).unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    db
}
fn runner(f: &Fixture, name: &str, enabled: bool) {
    db(f).execute("INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency) VALUES(?1,?2,?3,'host','fake','/project/'||?3,?4,1)",params![f.state.store.owner_id(),f.hat,name,enabled]).unwrap();
}
pub(super) fn command(p: &Value, permission: &str, key: &str, fields: Value) -> Value {
    let mut args = json!({"project_id":p["project_id"],"binding":p["binding"],"expected_runner_revision":p["runner_revision"],"capability_id":p["permissions"][permission],"request_key":key});
    args.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    args
}
fn counts(f: &Fixture) -> (i64, i64, i64, i64) {
    db(f).query_row("SELECT (SELECT count(*) FROM work_tickets),(SELECT count(*) FROM work_import_keys),(SELECT count(*) FROM external_work_commands),(SELECT count(*) FROM work_changes)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap()
}

#[tokio::test]
async fn paused_manifest_replay_go_edit_and_receipt_are_atomic() {
    let f = Fixture::new(None).await;
    runner(&f, "A", true);
    runner(&f, "B", false);
    let r = Reader::new(&f).await;
    for index in 0..2 {
        let p = r.grant(&f, index, &["intake", "events"]).await;
        let cursor = r.snapshot(&f, &p).await;
        let mut tickets: Vec<_> = (0..42)
            .map(|i| json!({"external_key":format!("K{i}"),"title":format!("Task {i}"),"manual_gate":i==31}))
            .collect();
        tickets[32]["dependencies"] = json!([{"key":"K31"}]);
        tickets.reverse();
        let args = command(&p, "intake", "batch", json!({"tickets":tickets}));
        let (one, two) = tokio::join!(
            f.rpc(&r.token, "work_import", args.clone()),
            f.rpc(&r.token, "work_import", args.clone())
        );
        let receipt = data(one);
        assert_eq!(data(two), receipt);
        assert_eq!(receipt["outcome"]["created"], 42);
        let ids = receipt["outcome"]["ticket_ids"].as_object().unwrap();
        assert_eq!(ids.len(), 42);
        for id in ids.values() {
            let t = f.state.store.get_ticket(&f.hat, id.as_str().unwrap()).unwrap();
            assert_eq!(t.status, "paused");
            assert!(t.original_request.contains("connected client"));
            assert!(t.authority.is_empty());
        }
        let status = json!({"project_id":p["project_id"],"operation_id":receipt["operation_id"]});
        assert_eq!(
            data(f.rpc(&r.token, "work_operation_get", status.clone()).await),
            receipt
        );
        let page = data(r.poll(&f, &p, &cursor).await);
        assert_eq!(page["events"].as_array().unwrap().len(), 42);
        assert!(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["operation_id"] == receipt["operation_id"] && e["reason"] == "ticket.paused")
        );
        let gate = f.state.store.get_ticket(&f.hat, ids["K31"].as_str().unwrap()).unwrap();
        assert!(gate.manual_gate);
        assert_eq!(
            f.state
                .store
                .get_ticket(&f.hat, ids["K32"].as_str().unwrap())
                .unwrap()
                .dependencies,
            vec![gate.id.clone()]
        );
        let mut conflict = args.clone();
        conflict["tickets"][0]["title"] = "Changed".into();
        denied(f.rpc(&r.token, "work_import", conflict).await, "request_key_conflict");
        assert!(p["permissions"]["run"].is_null());
        assert_eq!(
            f.rpc(&r.token, "work_run_ticket", json!({})).await["error"]["message"],
            "unknown_tool"
        );
        let p = r.change(&f, index, "edit", true).await;
        let edit = |id: &Value, k: &str| {
            command(
                &p,
                "edit",
                k,
                json!({"ticket_id":id,"expected_version":1,"patch":{"next_action":"Run the simulator"}}),
            )
        };
        denied(
            f.rpc(&r.token, "work_edit_ticket", edit(&ids["K31"], "gate")).await,
            "edit_unavailable",
        );
        let mut bad = edit(&ids["K32"], "bad");
        bad["patch"]["status"] = "queued".into();
        denied(f.rpc(&r.token, "work_edit_ticket", bad).await, "invalid_arguments");
        let patch = edit(&ids["K32"], "edit");
        let changed = data(f.rpc(&r.token, "work_edit_ticket", patch.clone()).await);
        assert_eq!(changed["outcome"]["ticket_version"], 2);
        assert_eq!(data(f.rpc(&r.token, "work_edit_ticket", patch).await), changed);
        denied(
            f.rpc(&r.token, "work_edit_ticket", edit(&ids["K32"], "stale")).await,
            "stale_version",
        );
        let t = f.state.store.get_ticket(&f.hat, ids["K32"].as_str().unwrap()).unwrap();
        assert_eq!(t.next_action, "Run the simulator");
        assert_eq!(t.dependencies, vec![gate.id]);
        assert_eq!(t.status, "paused");
        let db = db(&f);
        let actor: String = db
            .query_row(
                "SELECT actor FROM work_ticket_history WHERE ticket_id=?1 AND version=2",
                [t.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(actor.starts_with("external:") && actor.ends_with(changed["operation_id"].as_str().unwrap()));
        db.execute(
            "UPDATE work_runners SET revision=revision+1 WHERE project=?1",
            [p["project"].as_str().unwrap()],
        )
        .unwrap();
        assert_eq!(data(f.rpc(&r.token, "work_import", args.clone()).await), receipt);
        let mut stale = args.clone();
        stale["request_key"] = "stale revision".into();
        denied(f.rpc(&r.token, "work_import", stale).await, "stale_revision");
        r.change(&f, index, "intake", false).await;
        denied(f.rpc(&r.token, "work_operation_get", status).await, "not_found");
        r.change(&f, index, "intake", true).await;
        denied(f.rpc(&r.token, "work_import", args).await, "not_found");
    }
    assert_eq!(counts(&f).0, 84);
    assert_eq!(counts(&f).2, 4);
    assert_eq!(db(&f).query_row("SELECT (SELECT count(*) FROM work_attempts)+(SELECT count(*) FROM work_ready_positions)+(SELECT count(*) FROM work_import_receipts)",[],|r|r.get::<_,i64>(0)).unwrap(),0);
}

#[tokio::test]
async fn foreign_stale_deleted_and_invalid_inputs_leave_no_rows_or_events() {
    let f = Fixture::new(None).await;
    runner(&f, "A", true);
    runner(&f, "B", false);
    let r = Reader::new(&f).await;
    let p = r.grant(&f, 0, &["intake", "events", "edit"]).await;
    let other = r.grant(&f, 1, &[]).await;
    let create = command(
        &p,
        "intake",
        "a",
        json!({"fields":{"external_key":"A","title":"Alpha"}}),
    );
    let receipt = data(f.rpc(&r.token, "work_create_ticket", create.clone()).await);
    let id = receipt["outcome"]["ticket_ids"]["A"].as_str().unwrap();
    let foreign = f
        .state
        .store
        .create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(json!({"project":"B","title":"private","request_key":"secret"})).unwrap(),
        )
        .unwrap();
    let mut cross = create.clone();
    cross["project_id"] = other["project_id"].clone();
    denied(f.rpc(&r.token, "work_create_ticket", cross).await, "not_found");
    let edit = command(
        &p,
        "edit",
        "cross",
        json!({"ticket_id":foreign.id,"expected_version":1,"patch":{"next_action":"oops"}}),
    );
    denied(f.rpc(&r.token, "work_edit_ticket", edit).await, "not_found");
    let second = Reader::new(&f).await;
    second.grant(&f, 0, &["intake"]).await;
    denied(
        f.rpc(&second.token, "work_create_ticket", create.clone()).await,
        "not_found",
    );
    denied(
        f.rpc(
            &second.token,
            "work_operation_get",
            json!({"project_id":p["project_id"],"operation_id":receipt["operation_id"]}),
        )
        .await,
        "not_found",
    );
    let conn = db(&f);
    conn.execute("DELETE FROM work_tickets WHERE id=?1", [id]).unwrap();
    let before = counts(&f);
    assert_eq!(
        data(f.rpc(&r.token, "work_create_ticket", create.clone()).await),
        receipt
    );
    for (tickets, reason) in [
        (
            json!([{"external_key":"B","title":"new"},{"external_key":"A","title":"Alpha"}]),
            "work_import_conflict",
        ),
        (
            json!([{"external_key":"B","title":"new"},{"external_key":"B","title":"dup"}]),
            "work_import_duplicate",
        ),
        (
            json!([{"external_key":"B","title":"new"},{"external_key":"C","title":"c","dependencies":[{"id":foreign.id}]}]),
            "work_import_dependency",
        ),
        (
            json!([{"external_key":"B","title":"new","dependencies":[{"key":"C"}]},{"external_key":"C","title":"c","dependencies":[{"key":"B"}]}]),
            "ticket_dependency_cycle",
        ),
        (
            json!([{"external_key":"B","title":"new","status":"queued"}]),
            "work_import_manifest",
        ),
        (
            json!([{"external_key":"B","title":"new","authority":"operator"}]),
            "work_import_manifest",
        ),
        (
            json!([{"external_key":"B","title":"new","criteria":[{"text":"proof","evidence":"verified"}]}]),
            "work_import_manifest",
        ),
        (
            json!(vec![json!({"external_key":"k","title":"t"}); 129]),
            "work_import_manifest",
        ),
    ] {
        let input = command(&p, "intake", "invalid", json!({"tickets":tickets}));
        denied(f.rpc(&r.token, "work_import", input).await, reason);
        assert_eq!(counts(&f), before);
    }
    for field in [
        "actor",
        "cwd",
        "owner_id",
        "hat_id",
        "session_id",
        "approved",
        "runner",
        "run",
    ] {
        let mut spoof = create.clone();
        spoof[field] = "operator".into();
        denied(f.rpc(&r.token, "work_create_ticket", spoof).await, "invalid_arguments");
    }
    let mut stale = create.clone();
    stale["binding"] = "old".into();
    stale["request_key"] = "stale".into();
    denied(f.rpc(&r.token, "work_create_ticket", stale).await, "stale_revision");
    // Make the last insert fail after ticket, key and event writes.
    conn.execute_batch("CREATE TRIGGER reject_receipt BEFORE INSERT ON external_work_commands BEGIN SELECT RAISE(ABORT,'rollback fixture'); END;").unwrap();
    let mut fresh = create.clone();
    fresh["request_key"] = "rollback".into();
    fresh["fields"]["external_key"] = "new".into();
    assert_eq!(
        f.rpc(&r.token, "work_create_ticket", fresh.clone()).await["error"]["message"],
        "internal_error"
    );
    assert_eq!(counts(&f), before);
    conn.execute_batch("DROP TRIGGER reject_receipt;").unwrap();
    let mut too_big = fresh.clone();
    too_big["fields"]["description"] = "x".repeat(65536).into();
    let response=f.http.post(format!("{}/mcp/external/hennery",f.base)).bearer_auth(&r.token).json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"work_create_ticket","arguments":too_big}})).send().await.unwrap();
    assert_eq!(response.status(), 413);
    assert_eq!(response.json::<Value>().await.unwrap()["max_request_bytes"], 65536);
    conn.execute("UPDATE external_clients SET expires_at=1", []).unwrap();
    let response=f.http.post(format!("{}/mcp/external/hennery",f.base)).bearer_auth(&r.token).json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"work_create_ticket","arguments":fresh}})).send().await.unwrap();
    assert_eq!(response.status(), 401);
    assert_eq!(counts(&f), before);
}

#[tokio::test]
async fn subscriptions_reconcile_reversed_pages_and_ready_without_a_session() {
    let f = Fixture::new(None).await;
    runner(&f, "A", true);
    runner(&f, "B", false);
    let r = Reader::new(&f).await;
    let p = r.grant(&f, 0, &["events", "intake"]).await;
    let other = r.grant(&f, 1, &["events"]).await;
    let s = &f.state.store;
    let create = |key: &str, deps: Vec<String>| {
        s.create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(
                json!({"project":"A","title":key,"request_key":key,"dependencies":deps,"criteria":[{"text":"check"}]}),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let pre = create("upstream", vec![]);
    let next = create("downstream", vec![pre.id.clone()]);
    let get = || {
        f.rpc(
            &r.token,
            "work_get_ticket",
            json!({"project_id":p["project_id"],"ticket_id":next.id}),
        )
    };
    assert_eq!(data(get().await)["projection"]["primary_reason"], "dependency.open");
    let start = r.snapshot(&f, &p).await;
    denied(r.poll(&f, &other, &start).await, "resync_required");
    let second = Reader::new(&f).await;
    let p2 = second.grant(&f, 0, &["events"]).await;
    denied(second.poll(&f, &p2, &start).await, "resync_required");
    let second_start = second.snapshot(&f, &p2).await;
    let tickets: Vec<_> = (0..51)
        .map(|i| json!({"external_key":format!("L{i}"),"title":"private title"}))
        .collect();
    let receipt = data(
        f.rpc(
            &r.token,
            "work_import",
            command(&p, "intake", "many", json!({"tickets":tickets})),
        )
        .await,
    );
    s.update_ticket(&f.hat,&pre.id,"operator",&serde_json::from_value(json!({"expected_version":1,"request_key":"done","status":"done","criteria":[{"text":"check","evidence":"verified"}],"result":"private proof"})).unwrap()).unwrap();
    assert_eq!(
        db(&f)
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        0
    );
    let first = data(r.poll(&f, &p, &start).await);
    assert_eq!(first["events"].as_array().unwrap().len(), 50);
    assert_eq!(first["has_more"], true);
    let duplicate = data(r.poll(&f, &p, &start).await);
    assert_eq!(first["events"], duplicate["events"]);
    let last = data(r.poll(&f, &p, &first["next_cursor"]).await);
    assert_eq!(last["has_more"], false);
    let mut seen = std::collections::BTreeMap::new();
    for page in [last.clone(), duplicate, first] {
        assert!(!page.to_string().contains("private"));
        for event in page["events"].as_array().unwrap() {
            seen.insert(event["sequence"].as_i64().unwrap(), event.clone());
        }
    }
    assert_eq!(seen.len(), 53);
    assert_eq!(
        seen.values()
            .filter(|e| e["operation_id"] == receipt["operation_id"])
            .count(),
        51
    );
    let ready: Vec<_> = seen.values().filter(|e| e["kind"] == "ready.changed").collect();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0]["reason"], "dependency.completed");
    assert_eq!(ready[0]["ticket_id"], next.id);
    let exact = data(get().await);
    assert_eq!(exact["projection"]["task_state"], "ready");
    assert_eq!(exact["projection"]["ticket_version"], ready[0]["ticket_version"]);
    assert_eq!(data(r.poll(&f, &p, &last["next_cursor"]).await)["events"], json!([]));
    let restricted = data(second.poll(&f, &p2, &second_start).await);
    assert!(
        restricted["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["operation_id"].is_null())
    );
    let conn = db(&f);
    conn.execute("INSERT INTO work_attempts(owner_id,ticket_id,generation,host_id,agent,cwd,phase,budget,checkpoint) VALUES(?1,?2,1,'host','fake','/private','starting',1,'private checkpoint')",params![s.owner_id(),next.id]).unwrap();
    conn.execute("UPDATE work_attempts SET phase='running'", []).unwrap();
    let attempts = data(r.poll(&f, &p, &last["next_cursor"]).await);
    assert_eq!(attempts["events"][1]["generation"], 1);
    assert_eq!(attempts["events"][1]["reason"], "attempt.running");
    assert!(!attempts.to_string().contains("private"));
    // Retention gap. The next complete snapshot supplies a new usable cursor.
    conn.execute("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<4097)
      INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason) SELECT ?1,?2,'A','ready.changed','runner.settings' FROM n",params![s.owner_id(),f.hat]).unwrap();
    assert_eq!(counts(&f).3, 4096);
    let gap = r.poll(&f, &p, &attempts["next_cursor"]).await;
    assert_eq!(
        gap["result"]["structuredContent"]["data"]["error"]["recovery"],
        "restart_snapshot"
    );
    denied(gap, "resync_required");
    let fresh = r.snapshot(&f, &p).await;
    assert_eq!(data(r.poll(&f, &p, &fresh).await)["events"], json!([]));
}

#[tokio::test]
async fn revoke_after_authentication_before_body_never_delivers_events_or_writes() {
    let f = Fixture::new(None).await;
    runner(&f, "A", true);
    let r = Reader::new(&f).await;
    let p = r.grant(&f, 0, &["events", "intake"]).await;
    let cursor = r.snapshot(&f, &p).await;
    let create = command(
        &p,
        "intake",
        "create",
        json!({"fields":{"external_key":"A","title":"Alpha"}}),
    );
    let receipt = data(f.rpc(&r.token, "work_create_ticket", create).await);
    let before = counts(&f);
    for (name, cap, args) in [
        (
            "work_changes",
            "events",
            json!({"project_id":p["project_id"],"after":cursor}),
        ),
        (
            "work_create_ticket",
            "intake",
            command(
                &p,
                "intake",
                "racing",
                json!({"fields":{"external_key":"B","title":"Beta"}}),
            ),
        ),
    ] {
        let request = f
            .http
            .post(format!("{}/mcp/external/hennery", f.base))
            .bearer_auth(&r.token)
            .header("x-fixture-pause-body", "1")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}));
        let handle = tokio::spawn(request.send());
        tokio::time::timeout(std::time::Duration::from_secs(3), f.body_entered.notified())
            .await
            .unwrap();
        r.change(&f, 0, cap, false).await;
        f.body_release.notify_one();
        let body = handle.await.unwrap().unwrap().json::<Value>().await.unwrap();
        assert!(
            body["result"]["isError"] == true || body["error"]["message"] == "unknown_tool",
            "{body}"
        );
        assert!(!body.to_string().contains(receipt["operation_id"].as_str().unwrap()));
        assert!(body["result"]["structuredContent"].is_null());
        assert_eq!(counts(&f), before);
        r.change(&f, 0, cap, true).await;
    }
    denied(r.poll(&f, &p, &cursor).await, "resync_required");
}

#[tokio::test]
async fn expiry_while_polling_returns_only_the_challenge() {
    let f = Fixture::new(None).await;
    runner(&f, "A", false);
    let r = Reader::new(&f).await;
    let project = r.grant(&f, 0, &["events"]).await;
    let after = r.snapshot(&f, &project).await;
    f.state
        .store
        .create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(json!({"project":"A","title":"Only the reader","request_key":"create"})).unwrap(),
        )
        .unwrap();
    let request = f
        .http
        .post(format!("{}/mcp/external/hennery", f.base))
        .bearer_auth(&r.token)
        .header("x-fixture-pause-body", "1")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"work_changes","arguments":{"project_id":project["project_id"],"after":after}}}));
    let handle = tokio::spawn(request.send());
    tokio::time::timeout(std::time::Duration::from_secs(3), f.body_entered.notified())
        .await
        .unwrap();
    db(&f).execute("UPDATE external_clients SET expires_at=1", []).unwrap();
    f.body_release.notify_one();
    let response = handle.await.unwrap().unwrap();
    assert_eq!(response.status(), 401);
    assert!(!response.text().await.unwrap().contains("ticket_id"));
}
mod daily;
