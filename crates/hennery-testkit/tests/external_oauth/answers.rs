use super::{intake::*, *};

fn ordinary_question(f: &Fixture, hat: &str, project: &str, title: &str) -> (String, String) {
    let owner = f.state.store.owner_id();
    let c = db(f);
    c.execute(
        "INSERT OR IGNORE INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency)
         VALUES(?1,?2,?3,'host','fake','/fixture/'||?3,0,1)",
        params![owner, hat, project],
    )
    .unwrap();
    let ticket = f
        .state
        .store
        .create_ticket(
            hat,
            "operator",
            &serde_json::from_value(json!({"project":project,"title":title,"request_key":title})).unwrap(),
        )
        .unwrap();
    let text = format!("Which synthetic option should {title} use?");
    let ticket = f
        .state
        .store
        .update_ticket(
            hat,
            &ticket.id,
            "controller",
            &serde_json::from_value(json!({
                "status":"blocked","next_action":text,"request_key":format!("{title}-ask"),"expected_version":ticket.version
            }))
            .unwrap(),
        )
        .unwrap();
    c.execute(
        "INSERT INTO work_attempts(owner_id,ticket_id,generation,host_id,agent,cwd,phase,budget,question)
         VALUES(?1,?2,1,'host','fake','/fixture/'||?3,'stopped',1,?4)",
        params![owner, ticket.id, project, text],
    )
    .unwrap();
    let nonce = c
        .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get::<_, String>(0))
        .unwrap();
    c.execute(
        "INSERT INTO work_ordinary_questions(owner_id,id,ticket_id,generation,ticket_version,expires_at)
         VALUES(?1,?2,?3,1,?4,unixepoch()+600)",
        params![owner, nonce, ticket.id, ticket.version],
    )
    .unwrap();
    (ticket.id, nonce)
}

fn lookup(project: &Value, ticket: &str) -> Value {
    json!({"project_id":project["project_id"],"ticket_id":ticket})
}

fn reply(project: &Value, ticket: &str, nonce: &str, key: &str) -> Value {
    json!({
        "project_id":project["project_id"],"binding":project["binding"],"capability_id":project["permissions"]["answer"],
        "ticket_id":ticket,"decision_id":nonce,"expected_version":2,"generation":1,
        "request_key":key,"answer":"Use option one."
    })
}

#[tokio::test]
async fn external_work_answer_requires_exact_consent_and_commits_one_audited_response() {
    let f = Fixture::new(None).await;
    let (ticket, nonce) = ordinary_question(&f, &f.hat, "A", "ordinary");
    let (foreign, foreign_nonce) = ordinary_question(&f, &f.hat, "B", "foreign");
    let HatChange::Done(hat) = f.state.hosts.create_hat("Other", None, 0).unwrap() else {
        panic!()
    };
    let (hidden, _) = ordinary_question(&f, &hat.id, "A", "hidden");
    let client = Reader::new(&f).await;
    let project = client.grant(&f, 0, &[]).await;
    for tool in ["work_get_question", "work_answer"] {
        assert!(catalogue(&f, &client.token).await.contains(&tool.to_owned()));
    }
    denied(
        f.rpc(&client.token, "work_get_question", lookup(&project, &ticket))
            .await,
        "not_found",
    );
    let mut unconsented = reply(&client.projects(&f).await[0], &ticket, &nonce, "unconsented");
    unconsented["capability_id"] = json!("unissued");
    denied(f.rpc(&client.token, "work_answer", unconsented).await, "not_found");

    let project = client.change(&f, 0, "answer", true).await;
    let names = catalogue(&f, &client.token).await;
    assert!(names.iter().any(|name| name == "work_get_question"));
    assert!(names.iter().any(|name| name == "work_answer"));
    assert!(
        names
            .iter()
            .all(|name| !matches!(name.as_str(), "session_answer" | "work_go" | "work_stop_ticket"))
    );
    let capabilities = data(f.rpc(&client.token, "work_capabilities", json!({})).await);
    assert!(capabilities["projects"][0]["permissions"]["run"].is_null());
    assert_eq!(
        capabilities["projects"][0]["permissions"]["answer"],
        project["permissions"]["answer"]
    );

    for unseen in [&foreign, &hidden] {
        denied(
            f.rpc(&client.token, "work_get_question", lookup(&project, unseen))
                .await,
            "not_found",
        );
        denied(
            f.rpc(&client.token, "work_answer", reply(&project, unseen, &nonce, "unseen"))
                .await,
            "not_found",
        );
    }
    let stranger = Reader::new(&f).await;
    stranger.grant(&f, 0, &["answer"]).await;
    denied(
        f.rpc(
            &stranger.token,
            "work_answer",
            reply(&project, &ticket, &nonce, "another-client"),
        )
        .await,
        "not_found",
    );
    let read = data(
        f.rpc(&client.token, "work_get_question", lookup(&project, &ticket))
            .await,
    );
    let q = &read["question"];
    assert_eq!(q["decision_id"], nonce);
    assert_eq!(q["ticket_id"], ticket);
    assert_eq!(q["kind"], "ordinary_work_question");
    assert_eq!(q["version"], 2);
    assert_eq!(q["generation"], 1);
    assert_eq!(q["status"], "open");
    assert_eq!(q["text"], "Which synthetic option should ordinary use?");
    assert!(q["expires_at"].as_i64().unwrap() > unix_now());
    assert!(q["link"].as_str().unwrap().contains(&ticket));

    let request = reply(&project, &ticket, &nonce, "answer");
    for (field, value, code) in [
        ("expected_version", json!(1), "work_decision_conflict"),
        ("generation", json!(2), "work_decision_conflict"),
        (
            "decision_id",
            json!("4b22917447e8419e86a2224812bdd1ef"),
            "work_decision_conflict",
        ),
        ("binding", json!("former-binding"), "stale_revision"),
        ("operator", json!(true), "invalid_arguments"),
        ("effect_resolution", json!("verified_applied"), "invalid_arguments"),
    ] {
        let mut mutated = request.clone();
        mutated[field] = value;
        denied(f.rpc(&client.token, "work_answer", mutated).await, code);
    }
    let c = db(&f);
    c.execute_batch(
        "CREATE TRIGGER reject_test_answer BEFORE INSERT ON work_decision_receipts
        BEGIN SELECT RAISE(ABORT,'rollback fixture'); END;",
    )
    .unwrap();
    assert_eq!(
        f.rpc(&client.token, "work_answer", request.clone()).await["error"]["message"],
        "internal_error"
    );
    assert_eq!(f.state.store.get_ticket(&f.hat, &ticket).unwrap().status, "blocked");
    assert_eq!(
        data(
            f.rpc(&client.token, "work_get_question", lookup(&project, &ticket))
                .await
        ),
        read
    );
    c.execute_batch("DROP TRIGGER reject_test_answer").unwrap();

    let (answer, replay) = tokio::join!(
        f.rpc(&client.token, "work_answer", request.clone()),
        f.rpc(&client.token, "work_answer", request.clone()),
    );
    let answer = data(answer);
    assert_eq!(data(replay), answer);
    assert_eq!(answer["decision_id"], nonce);
    assert_eq!(answer["generation"], 1);
    assert_eq!(answer["execution"], "manual_start_required");
    assert_eq!(answer["status"], "queued");
    assert_eq!(answer["version"], 3);
    let mut changed = request.clone();
    changed["answer"] = json!("Use a different option.");
    denied(
        f.rpc(&client.token, "work_answer", changed).await,
        "ticket_request_conflict",
    );
    assert!(
        data(
            f.rpc(&client.token, "work_get_question", lookup(&project, &ticket))
                .await
        )["question"]
            .is_null()
    );
    let final_ticket = f.state.store.get_ticket(&f.hat, &ticket).unwrap();
    assert!(final_ticket.next_action.contains("Use option one."));
    let entry = final_ticket.history.iter().find(|h| h.version == 3).unwrap();
    assert!(entry.actor.starts_with("work-answer:external:"));
    assert_eq!(
        c.query_row(
            "SELECT count(*),(SELECT count(*) FROM work_decision_receipts) FROM work_attempts WHERE ticket_id=?1",
            [&ticket],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        )
        .unwrap(),
        (1, 1)
    );
    client.change(&f, 0, "answer", false).await;
    denied(f.rpc(&client.token, "work_answer", request).await, "not_found");
    // The operator owns the auto-start choice. The same text answer joins the
    // existing queue for a project that the operator configured to auto-start.
    c.execute(
        "UPDATE work_runners SET enabled=1,revision=revision+1 WHERE owner_id=?1 AND hat_id=?2 AND project='B'",
        params![f.state.store.owner_id(), f.hat],
    )
    .unwrap();
    let other_project = client.grant(&f, 1, &["answer"]).await;
    let automatic = data(
        f.rpc(
            &client.token,
            "work_answer",
            reply(&other_project, &foreign, &foreign_nonce, "auto"),
        )
        .await,
    );
    assert_eq!(automatic["execution"], "automatic_queue");
    assert_eq!(automatic["status"], "queued");
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM work_attempts WHERE ticket_id=?1",
            [&foreign],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn external_work_answer_refuses_privileged_expired_and_revoked_decisions() {
    let f = Fixture::new(None).await;
    let (runtime, runtime_nonce) = ordinary_question(&f, &f.hat, "A", "runtime");
    let (unknown, unknown_nonce) = ordinary_question(&f, &f.hat, "A", "external outcome");
    let (stop, stop_nonce) = ordinary_question(&f, &f.hat, "A", "stop proof");
    let (expired, expired_nonce) = ordinary_question(&f, &f.hat, "A", "expired");
    let (ordinary, ordinary_nonce) = ordinary_question(&f, &f.hat, "A", "revoke before answer");
    let c = db(&f);
    c.execute(
        "UPDATE work_attempts SET runtime_pending='permission' WHERE ticket_id=?1",
        [&runtime],
    )
    .unwrap();
    c.execute(
        "UPDATE work_attempts SET effect_pending=1 WHERE ticket_id=?1",
        [&unknown],
    )
    .unwrap();
    c.execute(
        "UPDATE work_attempts SET phase='stopping',stopping_since=1 WHERE ticket_id=?1",
        [&stop],
    )
    .unwrap();
    c.execute(
        "UPDATE work_ordinary_questions SET expires_at=1 WHERE ticket_id=?1",
        [&expired],
    )
    .unwrap();
    let client = Reader::new(&f).await;
    let project = client.grant(&f, 0, &["answer", "intake"]).await;
    let gate = data(f.rpc(&client.token, "work_create_ticket", json!({
        "project_id":project["project_id"],"binding":project["binding"],"capability_id":project["permissions"]["intake"],
        "expected_runner_revision":project["runner_revision"],"request_key":"gate",
        "fields":{"external_key":"GO","title":"Synthetic GO","manual_gate":true}
    })).await);
    let gate = gate["outcome"]["ticket_ids"]["GO"].as_str().unwrap();
    assert!(data(f.rpc(&client.token, "work_get_question", lookup(&project, gate)).await)["question"].is_null());
    denied(
        f.rpc(
            &client.token,
            "work_answer",
            reply(&project, gate, &ordinary_nonce, "fake-go"),
        )
        .await,
        "work_decision_conflict",
    );
    assert_eq!(f.state.store.get_ticket(&f.hat, gate).unwrap().status, "paused");
    for (id, nonce, code) in [
        (&runtime, &runtime_nonce, "work_decision_conflict"),
        (&unknown, &unknown_nonce, "work_decision_conflict"),
        (&stop, &stop_nonce, "work_decision_conflict"),
        (&expired, &expired_nonce, "work_decision_expired"),
    ] {
        assert!(data(f.rpc(&client.token, "work_get_question", lookup(&project, id)).await)["question"].is_null());
        denied(
            f.rpc(&client.token, "work_answer", reply(&project, id, nonce, "forbidden"))
                .await,
            code,
        );
    }
    let request = reply(&project, &ordinary, &ordinary_nonce, "revoked");
    client.change(&f, 0, "answer", false).await;
    denied(
        f.rpc(&client.token, "work_get_question", lookup(&project, &ordinary))
            .await,
        "not_found",
    );
    denied(f.rpc(&client.token, "work_answer", request.clone()).await, "not_found");
    let renewed = client.change(&f, 0, "answer", true).await;
    assert_ne!(renewed["permissions"]["answer"], project["permissions"]["answer"]);
    denied(f.rpc(&client.token, "work_answer", request).await, "not_found");
    let request = reply(&renewed, &ordinary, &ordinary_nonce, "rebind");
    c.execute(
        "UPDATE work_runners SET cwd='/new-fixture' WHERE owner_id=?1 AND hat_id=?2 AND project='A'",
        params![f.state.store.owner_id(), f.hat],
    )
    .unwrap();
    denied(f.rpc(&client.token, "work_answer", request.clone()).await, "not_found");
    c.execute(
        "UPDATE external_clients SET expires_at=1 WHERE owner_id=?1",
        [f.state.store.owner_id()],
    )
    .unwrap();
    let expired = f
        .http
        .post(format!("{}/mcp/external/hennery", f.base))
        .bearer_auth(&client.token)
        .json(
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"work_answer","arguments":request}}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(expired.status(), 401);
    assert_eq!(
        c.query_row("SELECT count(*) FROM work_decision_receipts", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(f.state.store.get_ticket(&f.hat, &ordinary).unwrap().version, 2);
}

#[tokio::test]
async fn operator_review_and_delegated_answer_consume_the_same_question_once() {
    let f = Fixture::new(None).await;
    let (ticket, decision) = ordinary_question(&f, &f.hat, "A", "concurrent-answers");
    let app = Reader::new(&f).await;
    let grant = app.grant(&f, 0, &["answer"]).await;
    let route = format!("{}/api/hats/{}/work/decisions/answer/{ticket}", f.base, f.hat);
    let review: Value = f
        .operator
        .get(&route)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(review["decision"]["version"], 2);
    let operator_answer = json!({
        "nonce":review["nonce"],"expires_at":review["expires_at"],"choice":"answer",
        "note":"Use the operator's option."
    });
    let (operator, delegated) = tokio::join!(
        f.operator.post(&route).json(&operator_answer).send(),
        f.rpc(
            &app.token,
            "work_answer",
            reply(&grant, &ticket, &decision, "competing-answer")
        )
    );
    let operator = operator.unwrap().status();
    let updated = f.state.store.get_ticket(&f.hat, &ticket).unwrap();
    assert_eq!((updated.version, updated.status.as_str()), (3, "queued"));
    let entry = updated.history.iter().find(|row| row.version == 3).unwrap();
    if operator.is_success() {
        assert_eq!(entry.actor, "operator:answer");
        denied(delegated, "work_decision_conflict");
    } else {
        assert_eq!(operator, reqwest::StatusCode::CONFLICT);
        assert!(entry.actor.starts_with("work-answer:external:"));
        assert_eq!(data(delegated)["version"], 3);
    }
    assert!(updated.authority.is_empty());
    assert_eq!(
        db(&f)
            .query_row(
                "SELECT (SELECT count(*) FROM work_attempts WHERE ticket_id=?1),
                        (SELECT enabled FROM work_runners WHERE owner_id=?2 AND hat_id=?3 AND project='A')",
                params![ticket, f.state.store.owner_id(), f.hat],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
            )
            .unwrap(),
        (1, false)
    );
}
