use super::*;
mod recovery;

fn endpoint(f: &Fixture) -> String {
    format!("{}/api/hats/{}/work/autopilot", f.base, f.hat)
}
async fn read(f: &Fixture) -> Value {
    let res = f
        .operator
        .get(format!("{}?project=A", endpoint(f)))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    res.json().await.unwrap()
}
fn start(review: &Value, budget: i64) -> Value {
    json!({"project":"A","request_key":"start","action":{"kind":"start","budget":budget,"duration_minutes":30,"delay_minutes":0,
        "review_expires":review["review_expires"],"nonce":review["nonce"]}})
}
async fn command(f: &Fixture, cmd: &Value, status: u16) -> Value {
    let res = f.operator.post(endpoint(f)).json(cmd).send().await.unwrap();
    let code = res.status();
    let body = res.json::<Value>().await.unwrap();
    assert_eq!(code, status, "{body}");
    body
}

async fn batch(f: &Fixture) -> Value {
    let mut rows = vec![row("SIM-A"), row("SIM-B")];
    for item in &mut rows {
        item["resources"] = json!(["simulator"]);
    }
    for i in 0..29 {
        let mut item = row(&format!("OFF-{i}"));
        item["resources"] = json!(["offline"]);
        item["dependencies"] = json!([{"key":"SIM-A"},{"key":"SIM-B"}]);
        rows.push(item);
    }
    let mut go = row("GO");
    go["manual_gate"] = json!(true);
    go["resources"] = json!(["offline"]);
    rows.push(go);
    for i in 0..10 {
        let mut item = row(&format!("HW-{i}"));
        // Neither explicit hardware nor a software task behind a GO may run.
        item["resources"] = if i == 0 { json!(["offline"]) } else { json!(["device"]) };
        item["dependencies"] = json!([{"key":"GO"}]);
        rows.push(item);
    }
    let review = post(f, "preview", &input(json!(rows)), 200).await;
    post(f, "apply", &confirm(&review), 200).await
}

#[tokio::test]
async fn scoped_review_is_single_use_and_fenced_by_principal_runner_and_live_versions() {
    let f = Fixture::new(None).await;
    runner(&f, true).await;
    let original = batch(&f).await;
    let review = read(&f).await;
    assert_eq!(review["members"].as_array().unwrap().len(), 31);
    assert_eq!(review["excluded"], 11);
    assert_eq!(counts(&f).1, 0);
    let cmd = start(&review, 4);
    let mut expired = cmd.clone();
    expired["action"]["review_expires"] = json!(unix_now() - 1);
    command(&f, &expired, 409).await;
    let (_, token) = access(&f).await;
    assert!(
        !f.http
            .post(endpoint(&f))
            .bearer_auth(token["access_token"].as_str().unwrap())
            .json(&cmd)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let cookie = f
        .state
        .operator
        .open_session("other", &hennery_testkit::owner_phc(&f.state.operator), unix_now())
        .unwrap()
        .unwrap();
    assert_eq!(
        f.operator
            .post(endpoint(&f))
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
    assert_eq!(
        f.operator
            .post(format!("{}/api/hats/{}/work/autopilot", f.base, other.id))
            .json(&cmd)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let mut wrong = cmd.clone();
    wrong["project"] = json!("B");
    command(&f, &wrong, 404).await;
    command(&f, &start(&review, 65), 400).await;
    db(&f)
        .execute("UPDATE work_runners SET revision=revision+1,enabled=0", [])
        .unwrap();
    command(&f, &cmd, 409).await;
    assert_eq!(read(&f).await["reason"], "runner.disabled");
    db(&f)
        .execute("UPDATE work_runners SET revision=revision+1,enabled=1", [])
        .unwrap();
    let cmd = start(&read(&f).await, 3);
    f.state
        .store
        .update_ticket(
            &f.hat,
            original["ticket_ids"]["SIM-A"].as_str().unwrap(),
            "operator",
            &serde_json::from_value(json!({
                "title":"Replacement","scope_confirmed":true,"request_key":"replacement","expected_version":1
            }))
            .unwrap(),
        )
        .unwrap();
    command(&f, &cmd, 409).await;
    let current = read(&f).await;
    assert_eq!(current["members"].as_array().unwrap().len(), 1);
    let cmd = start(&current, 3);
    let mut racing = cmd.clone();
    racing["request_key"] = json!("racing");
    let (a, b) = tokio::join!(command(&f, &cmd, 200), command(&f, &cmd, 200));
    assert_eq!(a, b);
    command(&f, &racing, 409).await;
    command(&f, &start(&current, 4), 409).await;
    let stop = json!({"project":"A","request_key":"stop","action":{"kind":"stop","run_id":a["run_id"]}});
    command(&f, &stop, 200).await;
    command(&f, &stop, 200).await;
    assert_eq!(command(&f, &cmd, 200).await, a);
    assert_eq!(read(&f).await["run"]["stopped"], "operator");
    assert_eq!(counts(&f).1, 0);
}

#[tokio::test]
async fn only_reviewed_software_starts_on_a_real_bridge_and_each_retry_consumes_a_slot() {
    let f = Fixture::with_work_bridge().await;
    let root = runner(&f, true).await;
    let client = Reader::scoped(&f, root.to_str().unwrap()).await;
    initialize(&f, &client).await;
    let project = client.grant(&f, 0, &["run"]).await;
    let mut host = ready(&f, &root).await;
    let receipt = batch(&f).await;
    let ids = &receipt["ticket_ids"];
    hennery_sessions::work_runner::start(&f.state);
    let review = read(&f).await;
    assert_eq!(counts(&f).1, 0);
    assert_eq!(
        db(&f)
            .query_row("SELECT count(*) FROM work_tickets WHERE status='paused'", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        42
    );
    let cmd = start(&review, 4);
    command(&f, &cmd, 200).await;
    // A real operator GO can satisfy prerequisites but cannot add a task to the scope.
    let go = f
        .operator
        .post(format!(
            "{}/api/hats/{}/work/tickets/{}/go",
            f.base,
            f.hat,
            ids["GO"].as_str().unwrap()
        ))
        .json(&json!({"request_key":"approve-fixture","note":"Checked synthetic gate","expected_version":1}))
        .send()
        .await
        .unwrap();
    assert_eq!(go.status(), 200, "{}", go.text().await.unwrap());
    let id = &ids["SIM-A"];
    let mut generations = vec![];
    for i in 0..4 {
        let token = tokio::time::timeout(Duration::from_secs(30), host.prompts.recv())
            .await
            .unwrap()
            .unwrap();
        let current = worker_request(&f, &token, "work_current", json!({})).await;
        assert_eq!(current["admission"]["kind"], "plan_autopilot");
        assert_eq!(current["admission"]["plan"]["used"], i + 1);
        let t = &current["ticket"];
        let name = t["title"].as_str().unwrap();
        if i < 3 {
            assert!(matches!(name, "SIM-A" | "SIM-B"));
        } else {
            assert!(name.starts_with("OFF-"));
            assert_eq!(
                db(&f)
                    .query_row("SELECT count(*) FROM work_tickets WHERE status='done'", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                3
            );
        }
        let generation = current["admission"]["generation"].as_i64().unwrap();
        generations.push((name.to_owned(), generation));
        let args = if i == 0 {
            assert_eq!(t["id"], *id);
            json!({"outcome":"wait","note":"Fixture network wait","wait_reason":"network","expected_version":t["version"],"request_key":"wait"})
        } else {
            json!({"outcome":"done","note":"Checked","result":"Synthetic simulation","criteria":[{"text":"Independent proof","evidence":"Recorded"}],"expected_version":t["version"],"request_key":"done"})
        };
        let result = worker_request(&f, &token, "work_report", args).await;
        if i == 0 {
            assert_eq!(result["status"], "waiting");
            db(&f)
                .execute(
                    "UPDATE work_attempts SET next_check=unixepoch()-1 WHERE ticket_id=?1",
                    [id.as_str().unwrap()],
                )
                .unwrap();
        } else {
            assert_eq!(result["status"], "done");
        }
        // A successor can already be first on the page in the same tick.
        tokio::time::timeout(Duration::from_secs(25), async {
            loop {
                let page = attempts(&f, &client, &project, &t["id"]).await;
                if page
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|a| a["generation"] == generation && a["phase"] == "stopped")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
    }
    assert!(generations.contains(&("SIM-A".to_owned(), 2)));
    tokio::time::timeout(Duration::from_secs(15), async {
        while read(&f).await["run"]["stopped"] != "budget" {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(counts(&f).1, 4);
    assert_eq!(
        db(&f)
            .query_row("SELECT count(*) FROM work_tickets WHERE status='paused'", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        38
    );
    assert_eq!(read(&f).await["run"]["occupied"], 0);
}

#[tokio::test]
async fn historical_receipts_and_unrelated_pauses_never_enter_a_new_run() {
    let f = Fixture::new(None).await;
    runner(&f, true).await;
    batch(&f).await;
    db(&f)
        .execute(
            "UPDATE work_plan_reviews SET receipt=json_remove(receipt,'$.additions')",
            [],
        )
        .unwrap();
    assert_eq!(read(&f).await["reason"], "plan.empty");
    let mut only = row("NEW");
    only["resources"] = json!(["offline"]);
    let preview = post(&f, "preview", &input(json!([only])), 200).await;
    post(&f, "apply", &confirm(&preview), 200).await;
    let next = read(&f).await;
    assert_eq!(next["members"].as_array().unwrap().len(), 1);
    assert_eq!(next["members"][0]["key"], "NEW");
    command(&f, &start(&next, 5), 200).await;
    assert_eq!(
        db(&f)
            .query_row("SELECT count(*) FROM work_pilot_members", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn stopped_and_missed_windows_do_not_fall_back_to_the_enabled_queue() {
    let f = Fixture::new(None).await;
    runner(&f, true).await;
    batch(&f).await;
    let mut cmd = start(&read(&f).await, 5);
    cmd["action"]["delay_minutes"] = json!(10);
    command(&f, &cmd, 200).await;
    assert_eq!(read(&f).await["reason"], "plan.scheduled");
    db(&f)
        .execute(
            "UPDATE work_pilot_runs SET starts=unixepoch()-120,expires=unixepoch()-1",
            [],
        )
        .unwrap();
    hennery_sessions::work_runner::start(&f.state);
    tokio::time::timeout(Duration::from_secs(12), async {
        while read(&f).await["run"]["stopped"] != "expired" {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(counts(&f).1, 0);
}

#[tokio::test]
async fn question_freezes_admission_and_stop_fences_the_resumed_worker() {
    let f = Fixture::with_work_bridge().await;
    let root = runner(&f, true).await;
    let client = Reader::scoped(&f, root.to_str().unwrap()).await;
    initialize(&f, &client).await;
    let project = client.grant(&f, 0, &["run"]).await;
    let mut host = ready(&f, &root).await;
    let receipt = batch(&f).await;
    let id = &receipt["ticket_ids"]["SIM-A"];
    let cmd = start(&read(&f).await, 4);
    let run = command(&f, &cmd, 200).await;
    let target = ticket(&f, &client, &project, "SIM-A").await;
    assert_eq!(target["ticket_id"], *id);
    let blocked = f
        .rpc(&client.token, "work_run_ticket", request(&project, &target, "outside"))
        .await;
    denied(blocked, "work_pilot_reserved");
    assert_eq!(counts(&f).1, 0);
    hennery_sessions::work_runner::start(&f.state);
    let token = tokio::time::timeout(Duration::from_secs(25), host.prompts.recv())
        .await
        .unwrap()
        .unwrap();
    let current = worker_request(&f, &token, "work_current", json!({})).await;
    for (name, args) in [
        ("work_capture", json!({"request_key":"child","title":"Add a child"})),
        (
            "work_link_source",
            json!({"request_key":"source","url":"https://example.test/fixture/1","expected_version":current["ticket"]["version"]}),
        ),
    ] {
        let reply: Value = f
            .http
            .post(format!("{}/mcp/builtin/work", f.base))
            .bearer_auth(&token)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":name,"arguments":args}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert!(reply.to_string().contains("operator_required"), "{reply}");
    }
    let question=worker_request(&f,&token,"work_report",json!({"outcome":"ask","note":"Choose one test option","expected_version":current["ticket"]["version"],"request_key":"ask"})).await;
    assert_eq!(question["status"], "blocked");
    wait_attempt(&f, &client, &project, id, 1, "stopped").await;
    assert_eq!(read(&f).await["reason"], "plan.decision");
    assert_eq!(counts(&f).1, 1);
    let answer = json!({"expected_version":question["version"],"request_key":"answer","answer":"Use option A"});
    for _ in 0..2 {
        let res = f
            .operator
            .post(format!(
                "{}/api/hats/{}/work/tickets/{}/answer",
                f.base,
                f.hat,
                id.as_str().unwrap()
            ))
            .json(&answer)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    }
    let second = tokio::time::timeout(Duration::from_secs(25), host.prompts.recv())
        .await
        .unwrap()
        .unwrap();
    let resumed = worker_request(&f, &second, "work_current", json!({})).await;
    assert_eq!(resumed["ticket"]["id"], *id);
    assert_eq!(resumed["admission"]["generation"], 2);
    let stop = json!({"project":"A","request_key":"withdraw","action":{"kind":"stop","run_id":run["run_id"]}});
    command(&f, &stop, 200).await;
    let res = f
        .http
        .post(format!("{}/mcp/builtin/work", f.base))
        .bearer_auth(second)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"work_current","arguments":{}}}))
        .send()
        .await
        .unwrap();
    let body = res.text().await.unwrap();
    assert!(
        !body.contains("Choose one test option") && !body.contains("SIM-A"),
        "{body}"
    );
    wait_attempt(&f, &client, &project, id, 2, "stopped").await;
    assert_eq!(counts(&f).1, 2);
    assert_eq!(read(&f).await["run"]["occupied"], 0);
}
