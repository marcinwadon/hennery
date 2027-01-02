use super::*;
use hennery_kernel::hats::HatChange;
use rusqlite::params;

async fn access(f: &Fixture) -> (String, Value) {
    access_from(f, "/project").await
}

async fn access_from(f: &Fixture, root: &str) -> (String, Value) {
    let client = f.client().await;
    let id = f.pending(&client).await;
    let mut grant = f.grant(&id, true);
    grant["read_metadata"] = json!(false);
    grant["existing_sessions"] = json!(false);
    grant["roots"][0]["root"] = json!(root);
    let response: Value = f
        .operator
        .post(format!("{}/api/external-oauth/consent", f.base))
        .json(&grant)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let callback = Url::parse(response["redirect_uri"].as_str().unwrap()).unwrap();
    let code = callback.query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string();
    let token = f.token(&client, &code).await;
    (client, token)
}
async fn catalogue(f: &Fixture, token: &str) -> Vec<String> {
    let body: Value = f
        .http
        .post(format!("{}/mcp/external/hennery", f.base))
        .bearer_auth(token)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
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
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}
fn data(body: Value) -> Value {
    assert_eq!(body["result"]["isError"], false, "{body}");
    body["result"]["structuredContent"]["data"].clone()
}
fn denied(body: Value, code: &str) {
    assert_eq!(body["result"]["isError"], true, "{body}");
    assert_eq!(body["result"]["content"][0]["text"], code);
}

#[tokio::test]
async fn read_consent_is_exact_revocable_and_survives_refresh() {
    let f = Fixture::new(None).await;
    let (client, token) = access(&f).await;
    let bearer = token["access_token"].as_str().unwrap();
    let grant = f.state.store.external_clients().unwrap().pop().unwrap();
    let HatChange::Done(other) = f.state.hosts.create_hat("Other", None, 0).unwrap() else {
        panic!()
    };
    let create = |hat: &str, p: &str, k: &str| {
        f.state.store.create_ticket(hat,"operator",&serde_json::from_value(json!({
        "title":k,"project":p,"request_key":k,"criteria":[{"text":"one"},{"text":"two"}],"description":"secret description"
    })).unwrap()).unwrap().id
    };
    let a = create(&f.hat, "A", "allowed");
    let a2 = create(&f.hat, "A", "second");
    let b = create(&f.hat, "B", "foreign");
    let hidden = create(&other.id, "A", "other hat");
    let db = rusqlite::Connection::open(f._dir.path().join("test.db")).unwrap();
    let owner = f.state.store.owner_id();
    db.execute("INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency) VALUES(?1,?2,'A','host','fake','/local-only',0,1)",params![owner,f.hat]).unwrap();
    db.execute(
        "INSERT INTO work_import_keys VALUES(?1,?2,'A','KEY-1',?3,'x')",
        params![owner, f.hat, a],
    )
    .unwrap();
    db.execute(
        "INSERT INTO work_ticket_dependencies VALUES(?1,?2,?3,?4)",
        params![owner, f.hat, a2, b],
    )
    .unwrap();
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<51)
     INSERT INTO work_attempts(owner_id,ticket_id,generation,host_id,agent,cwd,phase,budget,checkpoint)
     SELECT ?1,?2,i,'host','fake','/private','stopped',1,'secret log' FROM n",
        params![owner, a],
    )
    .unwrap();
    f.state
        .store
        .create_session("private-session", "host", "fake", "/project", &f.hat, None)
        .unwrap();
    for p in ["A", "B"] {
        db.execute("INSERT INTO work_config_proposals(owner_id,hat_id,session_id,id,project,kind,config,request_key,request_hash,turn_id)
        VALUES(?1,?2,'private-session',?3,?3,'runner','{\"secret\":true}',?3,'hash','turn')",params![owner,f.hat,p]).unwrap();
    }
    let path = format!("{}/api/external-clients/{}/work", f.base, grant.client_id);
    let rows: Vec<Value> = f.operator.get(&path).send().await.unwrap().json().await.unwrap();
    assert_eq!(rows.len(), 2);
    let id = &rows[0]["project_id"];
    let command = |current: &Value, allow: bool| json!({"project_id":current["project_id"],"binding":current["binding"],"revision":current["revision"],"consent_id":current["consent_id"],"allow":allow});
    let allow = command(&rows[0], true);
    let list = json!({"project_id":id});
    let before = catalogue(&f, bearer).await;
    denied(f.rpc(bearer, "work_capabilities", json!({})).await, "not_found");
    denied(f.rpc(bearer, "work_list_tickets", list.clone()).await, "not_found");
    assert!(
        !f.http
            .post(&path)
            .bearer_auth(bearer)
            .json(&allow)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let consent: Vec<Value> = f
        .operator
        .post(&path)
        .json(&allow)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(consent[0]["consent_id"].is_string());
    assert_eq!(f.operator.post(&path).json(&allow).send().await.unwrap().status(), 409);
    let names = catalogue(&f, bearer).await;
    assert_eq!(names.iter().filter(|n| n.starts_with("work_")).count(), 14);
    assert_eq!(names, before);
    assert!(!names.iter().any(|n| n == "session_list"));
    let caps = data(f.rpc(bearer, "work_capabilities", json!({})).await);
    assert_eq!(
        caps["projects"],
        json!([{"project_id":id,"project":"A","hat_id":f.hat}])
    );
    for tool in [
        "work_import",
        "work_run_ticket",
        "work_stop_ticket",
        "work_go",
        "work_edit_ticket",
    ] {
        assert_eq!(
            f.rpc(bearer, tool, list.clone()).await["error"]["message"],
            "unknown_tool"
        );
    }
    for bad in [&b, &hidden] {
        for tool in ["work_get_ticket", "work_list_attempts"] {
            denied(
                f.rpc(bearer, tool, json!({"project_id":id,"ticket_id":bad})).await,
                "not_found",
            );
        }
    }
    denied(
        f.rpc(bearer, "work_list_tickets", json!({"project_id":rows[1]["project_id"]}))
            .await,
        "not_found",
    );
    denied(
        f.rpc(bearer, "work_list_tickets", json!({"project_id":id,"cwd":"/private"}))
            .await,
        "invalid_arguments",
    );
    denied(
        f.rpc(bearer, "work_proposal_get", json!({"project_id":id,"proposal_id":"B"}))
            .await,
        "not_found",
    );
    let proposals = data(f.rpc(bearer, "work_list_proposals", list.clone()).await);
    assert_eq!(
        proposals["proposals"],
        json!([{"proposal_id":"A","kind":"runner","status":"pending"}])
    );
    let all = data(f.rpc(bearer, "work_list_tickets", list.clone()).await);
    assert_eq!(all["tickets"].as_array().unwrap().len(), 2);
    assert!(!all.to_string().contains(&b));
    let one = data(
        f.rpc(
            bearer,
            "work_list_tickets",
            json!({"project_id":id,"external_key":"KEY-1"}),
        )
        .await,
    );
    assert_eq!(one["tickets"][0]["ticket_id"], a);
    let detail = data(
        f.rpc(
            bearer,
            "work_get_ticket",
            json!({"project_id":id,"ticket_id":a,"limit":1}),
        )
        .await,
    );
    assert_eq!(detail["criteria"][0]["text"], "one");
    assert_eq!(detail["projection"]["primary_reason"], "runner.disabled");
    assert_eq!(detail["projection"]["outcome_limit"], 12);
    assert_eq!(detail["projection"]["generation"], 51);
    db.execute(
        "INSERT INTO work_ticket_dependencies VALUES(?1,?2,?3,?4)",
        params![owner, f.hat, a2, a],
    )
    .unwrap();
    let dependencies = data(
        f.rpc(bearer, "work_get_ticket", json!({"project_id":id,"ticket_id":a2}))
            .await,
    );
    assert_eq!(
        dependencies["dependencies"],
        json!([{"ticket_id":a,"status":"queued","external_key":"KEY-1"}])
    );
    assert!(!dependencies.to_string().contains(&b));
    let next = data(
        f.rpc(
            bearer,
            "work_get_ticket",
            json!({"project_id":id,"ticket_id":a,"after":detail["next_cursor"]}),
        )
        .await,
    );
    assert_eq!(next["criteria"][0]["text"], "two");
    let url = format!("{}/api/hats/{}", f.base, f.hat);
    let operator: Value = f
        .operator
        .get(format!("{url}/work/tickets/{a}/execution"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cards: Value = f
        .operator
        .get(format!("{url}/tickets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for field in [
        "external_key",
        "primary_reason",
        "host_ready",
        "generation",
        "execution_state",
        "task_state",
    ] {
        let card = cards["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == a)
            .unwrap();
        assert_eq!(card["projection"][field], detail["projection"][field]);
        assert_eq!(operator["projection"][field], detail["projection"][field]);
    }
    let first = data(
        f.rpc(
            bearer,
            "work_list_attempts",
            json!({"project_id":id,"ticket_id":a,"limit":50}),
        )
        .await,
    );
    assert_eq!(first["attempts"].as_array().unwrap().len(), 50);
    assert_eq!(first["attempts"][49]["generation"], 2);
    for v in [&detail, &first, &all] {
        for private in [
            "secret",
            "private-session",
            "/private",
            "/local-only",
            "checkpoint",
            "session_id",
        ] {
            assert!(!v.to_string().contains(private));
        }
    }
    let cursor = &first["next_cursor"];
    let more = json!({"project_id":id,"ticket_id":a,"before":cursor});
    denied(
        f.rpc(
            bearer,
            "work_list_attempts",
            json!({"project_id":id,"ticket_id":a2,"before":cursor}),
        )
        .await,
        "invalid_arguments",
    );
    let (_, second) = access(&f).await;
    denied(
        f.rpc(
            second["access_token"].as_str().unwrap(),
            "work_list_attempts",
            more.clone(),
        )
        .await,
        "not_found",
    );
    let refresh: Value = f
        .http
        .post(format!("{}/oauth/external/token", f.base))
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &client),
            ("resource", &f.resource()),
            ("refresh_token", token["refresh_token"].as_str().unwrap()),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = refresh["access_token"].as_str().unwrap();
    db.execute("UPDATE work_runners SET revision=revision+1,concurrency=2", [])
        .unwrap();
    let last = data(f.rpc(bearer, "work_list_attempts", more.clone()).await);
    assert_eq!(last["attempts"][0]["generation"], 1);
    assert!(last["next_cursor"].is_null());
    let removed: Vec<Value> = f
        .operator
        .post(&path)
        .json(&command(&consent[0], false))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    denied(f.rpc(bearer, "work_list_attempts", more.clone()).await, "not_found");
    assert_eq!(f.operator.post(&path).json(&allow).send().await.unwrap().status(), 409);
    let allow = command(&removed[0], true);
    assert_eq!(f.operator.post(&path).json(&allow).send().await.unwrap().status(), 200);
    denied(f.rpc(bearer, "work_list_attempts", more).await, "invalid_arguments");
    db.execute("UPDATE work_runners SET cwd='/new'", []).unwrap();
    denied(f.rpc(bearer, "work_list_tickets", list.clone()).await, "not_found");
    assert_eq!(f.operator.post(&path).json(&allow).send().await.unwrap().status(), 409);
    db.execute(
        "UPDATE external_clients SET expires_at=1 WHERE id=?1",
        [grant.client_id],
    )
    .unwrap();
    let expired = f
        .http
        .post(format!("{}/mcp/external/hennery", f.base))
        .bearer_auth(bearer)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(expired.status(), 401);
}

mod answers;
mod discovery;
mod intake;
mod runs;
