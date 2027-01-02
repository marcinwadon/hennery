use super::*;
mod autopilot;

fn path(f: &Fixture, action: &str) -> String {
    format!("{}/api/hats/{}/work/plans/{action}", f.base, f.hat)
}
fn input(rows: Value) -> Value {
    json!({"project":"A","schema":1,"tickets":rows})
}
fn confirm(p: &Value) -> Value {
    json!({"project":"A","preview_id":p["preview_id"],"digest":p["digest"],"confirm_changes":true})
}
async fn post(f: &Fixture, action: &str, body: &Value, status: u16) -> Value {
    let res = f.operator.post(path(f, action)).json(body).send().await.unwrap();
    let code = res.status();
    let v = res.json::<Value>().await.unwrap();
    assert_eq!(code, status, "{v}");
    v
}
fn db(f: &Fixture) -> rusqlite::Connection {
    rusqlite::Connection::open(f._dir.path().join("test.db")).unwrap()
}
fn counts(f: &Fixture) -> (i64, i64, i64) {
    db(f).query_row("SELECT (SELECT count(*) FROM work_tickets),(SELECT count(*) FROM work_attempts),(SELECT count(*) FROM work_changes)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap()
}
fn row(key: &str) -> Value {
    json!({"external_key":key,"title":key,"status":"paused","criteria":[{"text":"Independent proof"}]})
}

#[tokio::test]
async fn one_atomic_paused_batch_is_stable_across_retries_with_either_runner_policy() {
    for enabled in [false, true] {
        let f = Fixture::new(None).await;
        runner(&f, enabled).await;
        let mut rows = vec![row("SIM-A"), row("SIM-B")];
        for i in 0..29 {
            let mut item = row(&format!("OFF-{i}"));
            item["dependencies"] = json!([{"key":"SIM-A"},{"key":"SIM-B"}]);
            item["resources"] = json!(["offline"]);
            item["milestone"] = json!("Offline");
            rows.push(item);
        }
        let mut gate = row("GO");
        gate["manual_gate"] = json!(true);
        gate["dependencies"] = json!([{"key":"OFF-28"}]);
        rows.push(gate);
        for i in 0..10 {
            let mut item = row(&format!("DEVICE-{i}"));
            item["dependencies"] = json!([{"key":"GO"}]);
            item["resources"] = json!(["device"]);
            rows.push(item);
        }
        rows.reverse();
        let body = input(json!(rows));
        let before = counts(&f);
        let preview = post(&f, "preview", &body, 200).await;
        assert_eq!(preview["changes"], 42);
        assert_eq!(preview["rows"][0]["key"], "SIM-A");
        assert_eq!(counts(&f), before);
        let cmd = confirm(&preview);
        let (receipt, retry) = tokio::join!(post(&f, "apply", &cmd, 200), post(&f, "apply", &cmd, 200));
        assert_eq!(receipt, retry);
        assert_eq!(receipt["revision"], 1);
        assert_eq!(receipt["created"], 42);
        assert_eq!(receipt["ticket_ids"].as_object().unwrap().len(), 42);
        assert_eq!(post(&f, "preview", &body, 200).await["changes"], 0);
        let page = f.state.store.ticket_page(&f.hat, "", 100).unwrap();
        assert_eq!(page.tickets.len(), 42);
        assert!(
            page.tickets
                .iter()
                .all(|t| t.status == "paused" && t.version == 1 && t.delivery.is_none())
        );
        assert_eq!(page.tickets.iter().filter(|t| t.manual_gate).count(), 1);
        assert_eq!(
            page.tickets
                .iter()
                .filter(|t| t.milestone.as_deref() == Some("Offline") && t.plan_resources == ["offline"])
                .count(),
            29
        );
        assert_eq!(counts(&f).1, 0);
    }
}

#[tokio::test]
async fn preview_rechecks_identity_expiry_competing_key_and_runner_before_any_write() {
    let f = Fixture::new(None).await;
    runner(&f, false).await;
    let body = input(json!([row("A"), row("B")]));
    let cmd = confirm(&post(&f, "preview", &body, 200).await);
    let (_, token) = access(&f).await;
    for (action, data) in [("preview", &body), ("apply", &cmd)] {
        assert!(
            !f.http
                .post(path(&f, action))
                .bearer_auth(token["access_token"].as_str().unwrap())
                .json(data)
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
    }
    let cookie = f
        .state
        .operator
        .open_session("other", &hennery_testkit::owner_phc(&f.state.operator), unix_now())
        .unwrap()
        .unwrap();
    assert_eq!(
        f.operator
            .post(path(&f, "apply"))
            .header(
                "cookie",
                format!("{}={cookie}", hennery_kernel::operator::session_cookie_name(true))
            )
            .json(&cmd)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let HatChange::Done(other) = f.state.hosts.create_hat("Other", None, 0).unwrap() else {
        panic!()
    };
    for (hat, project) in [(&other.id, "A"), (&f.hat, "B")] {
        f.state
            .store
            .create_ticket(
                hat,
                "operator",
                &serde_json::from_value(json!({"title":"Other","request_key":project,"project":project})).unwrap(),
            )
            .unwrap();
        let mut swap = cmd.clone();
        swap["project"] = json!(project);
        assert_eq!(
            f.operator
                .post(format!("{}/api/hats/{hat}/work/plans/apply", f.base))
                .json(&swap)
                .send()
                .await
                .unwrap()
                .status(),
            409
        );
    }
    db(&f).execute("UPDATE work_plan_reviews SET expires=0", []).unwrap();
    post(&f, "apply", &cmd, 409).await;
    let cmd = confirm(&post(&f, "preview", &body, 200).await);
    db(&f)
        .execute("UPDATE work_runners SET revision=revision+1,enabled=1", [])
        .unwrap();
    post(&f, "apply", &cmd, 409).await;
    let cmd = confirm(&post(&f, "preview", &body, 200).await);
    let competitor = confirm(&post(&f, "preview", &input(json!([row("A")])), 200).await);
    post(&f, "apply", &competitor, 200).await;
    let before = counts(&f);
    post(&f, "apply", &cmd, 409).await;
    post(
        &f,
        "preview",
        &input(json!([{"title":"big","external_key":"A","description":"X".repeat(65*1024)}])),
        413,
    )
    .await;
    post(
        &f,
        "preview",
        &input(json!([{"title":"x","external_key":"Z","authority":"launch"}])),
        422,
    )
    .await;
    post(
        &f,
        "preview",
        &input(json!([{"title":"x","external_key":"Z","status":"queued"}])),
        422,
    )
    .await;
    assert_eq!(counts(&f), before);
}

#[tokio::test]
async fn edits_compare_current_edges_and_criteria_without_changing_old_receipts() {
    let f = Fixture::new(None).await;
    runner(&f, false).await;
    let mut b = row("B");
    b["dependencies"] = json!([{"key":"A"}]);
    let first = confirm(&post(&f, "preview", &input(json!([row("A"), b])), 200).await);
    let saved = post(&f, "apply", &first, 200).await;
    let a = saved["ticket_ids"]["A"].as_str().unwrap();
    let mut change = row("A");
    change["expected_version"] = json!(1);
    change["dependencies"] = json!([{"key":"B"}]);
    let cycle = post(&f, "preview", &input(json!([change, row("C")])), 200).await;
    assert_eq!(cycle["conflicts"], true);
    post(&f, "apply", &confirm(&cycle), 409).await;
    b["dependencies"] = json!([{"id":a},{"key":"A"}]);
    post(&f, "preview", &input(json!([b])), 400).await;
    b["dependencies"] = json!([{"id":"unknown"}]);
    post(&f, "preview", &input(json!([b])), 400).await;
    change["dependencies"] = json!([]);
    change["manual_gate"] = json!(true);
    assert_eq!(
        post(&f, "preview", &input(json!([change])), 200).await["conflicts"],
        true
    );
    let stale = confirm(
        &post(
            &f,
            "preview",
            &input(json!([{"external_key":"C","title":"C","dependencies":[{"key":"A"}]}])),
            200,
        )
        .await,
    );
    let t = f
        .state
        .store
        .update_ticket(
            &f.hat,
            a,
            "operator",
            &serde_json::from_value(json!({
                "request_key":"evidence","expected_version":1,"criteria":[{"text":"Independent proof","evidence":"old"}]
            }))
            .unwrap(),
        )
        .unwrap();
    assert!(t.criteria[0].evidence.is_some());
    post(&f, "apply", &stale, 409).await;
    change["manual_gate"] = json!(false);
    change["criteria"] = json!([{"text":"New proof"}]);
    assert_eq!(
        post(&f, "preview", &input(json!([change])), 200).await["conflicts"],
        true
    );
    change["expected_version"] = json!(2);
    change["dependencies"] = json!([{"key":"C"}]);
    let diff = post(&f, "preview", &input(json!([change, row("C")])), 200).await;
    assert_eq!(diff["edits"], 1);
    let receipt = post(&f, "apply", &confirm(&diff), 200).await;
    assert_eq!(receipt["revision"], 2);
    let t = f.state.store.get_ticket(&f.hat, a).unwrap();
    assert_eq!(t.version, 3);
    assert_eq!(t.dependencies[0], receipt["ticket_ids"]["C"]);
    assert_eq!(t.criteria[0].text, "New proof");
    assert!(t.criteria[0].evidence.is_none());
    assert_eq!(post(&f, "apply", &first, 200).await, saved);
    assert_eq!(counts(&f).0, 3);
    f.state
        .store
        .update_ticket(
            &f.hat,
            a,
            "operator",
            &serde_json::from_value(json!({
                "request_key":"queued","expected_version":3,"status":"queued"
            }))
            .unwrap(),
        )
        .unwrap();
    change["expected_version"] = json!(4);
    change["title"] = json!("Changed");
    let bad = post(&f, "preview", &input(json!([change, row("D")])), 200).await;
    assert_eq!(bad["conflicts"], true);
    post(&f, "apply", &confirm(&bad), 409).await;
    assert_eq!(counts(&f).0, 3);
}

#[tokio::test]
async fn late_failure_rolls_back_keys_events_and_versions_and_preserves_the_review() {
    let f = Fixture::new(None).await;
    runner(&f, false).await;
    let mut b = row("B");
    b["dependencies"] = json!([{"key":"A"}]);
    let first = confirm(&post(&f, "preview", &input(json!([row("A"), b])), 200).await);
    let initial = post(&f, "apply", &first, 200).await;
    let mut a = row("A");
    a["expected_version"] = json!(1);
    a["title"] = json!("First edit");
    b["expected_version"] = json!(1);
    b["title"] = json!("Second edit");
    let edit = confirm(&post(&f, "preview", &input(json!([a, b, row("C")])), 200).await);
    let before = counts(&f);
    db(&f)
        .execute_batch(
            "CREATE TRIGGER reject_receipt BEFORE UPDATE OF receipt ON work_plan_reviews
        BEGIN SELECT RAISE(ABORT,'synthetic receipt error'); END;",
        )
        .unwrap();
    post(&f, "apply", &edit, 500).await;
    assert_eq!(counts(&f), before);
    assert_eq!(
        f.state
            .store
            .get_ticket(&f.hat, initial["ticket_ids"]["A"].as_str().unwrap())
            .unwrap()
            .version,
        1
    );
    db(&f).execute_batch("DROP TRIGGER reject_receipt").unwrap();
    let result = post(&f, "apply", &edit, 200).await;
    assert_eq!(result["created"], 1);
    assert_eq!(result["edited"], 2);
    assert_eq!(result["revision"], 2);
    let foreign = f
        .state
        .store
        .create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(json!({"title":"Other","request_key":"other","project":"B"})).unwrap(),
        )
        .unwrap();
    let mut d = row("D");
    d["dependencies"] = json!([{"id":foreign.id}]);
    let denied = post(&f, "preview", &input(json!([d])), 400).await;
    assert!(!denied.to_string().contains(&foreign.id));
    db(&f)
        .execute(
            "DELETE FROM work_tickets WHERE id=?1",
            [result["ticket_ids"]["C"].as_str().unwrap()],
        )
        .unwrap();
    let deleted = post(&f, "preview", &input(json!([row("C")])), 200).await;
    assert_eq!(deleted["conflicts"], true);
    post(&f, "apply", &confirm(&deleted), 409).await;
}

#[tokio::test]
async fn operator_logout_while_the_apply_body_is_in_flight_leaves_no_effect() {
    let f = Fixture::new(None).await;
    runner(&f, true).await;
    let cmd = confirm(&post(&f, "preview", &input(json!([row("A")])), 200).await);
    let before = counts(&f);
    let req = f
        .operator
        .post(path(&f, "apply"))
        .header("x-fixture-pause-body", "1")
        .json(&cmd);
    let request = tokio::spawn(async move { req.send().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(5), f.body_entered.notified())
        .await
        .unwrap();
    assert_eq!(
        f.operator
            .post(format!("{}/api/auth/logout", f.base))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    f.body_release.notify_one();
    assert_eq!(request.await.unwrap().status(), 403);
    assert_eq!(counts(&f), before);
}
