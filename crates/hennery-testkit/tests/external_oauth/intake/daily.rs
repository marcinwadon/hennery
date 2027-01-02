use super::*;

async fn read(f: &Fixture, path: &str) -> Value {
    let resp = f.operator.get(path).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{path}");
    resp.json().await.unwrap()
}
async fn submit(f: &Fixture, path: &str, payload: &Value) -> u16 {
    f.operator
        .post(path)
        .json(payload)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}
fn choice(snapshot: &Value, choice: &str) -> Value {
    json!({"nonce":snapshot["nonce"],"expires_at":snapshot["expires_at"],"choice":choice})
}
fn create(f: &Fixture, title: &str) -> String {
    f.state
        .store
        .create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(
                json!({"request_key":title,"project":"A","title":title,"description":"not for the summary"}),
            )
            .unwrap(),
        )
        .unwrap()
        .id
}

#[tokio::test]
async fn scoped_gate_review_requires_the_observing_operator_and_consumes_one_version() {
    let f = Fixture::new(None).await;
    runner(&f, "A", false);
    let r = Reader::new(&f).await;
    let p = r.grant(&f, 0, &["intake", "events"]).await;
    let after = r.snapshot(&f, &p).await;
    let ids = &data(
        f.rpc(
            &r.token,
            "work_import",
            command(
                &p,
                "intake",
                "go",
                json!({"tickets":[
                  {"external_key":"gate","manual_gate":true,"title":"Inspect simulator"},
                  {"external_key":"child","title":"Next","dependencies":[{"key":"gate"}]},
                  {"external_key":"another","manual_gate":true,"title":"Another"}
                ]}),
            ),
        )
        .await,
    )["outcome"]["ticket_ids"];
    let gate = ids["gate"].as_str().unwrap();
    let child = ids["child"].as_str().unwrap();
    let path = format!("{}/api/hats/{}/work/decisions/go/{gate}", f.base, f.hat);
    let HatChange::Done(other) = f.state.hosts.create_hat("Other", None, 0).unwrap() else {
        panic!()
    };
    let foreign = path.replace(&f.hat, &other.id);
    assert_eq!(f.operator.get(&foreign).send().await.unwrap().status(), 404);
    assert_eq!(
        f.http.get(&path).bearer_auth(&r.token).send().await.unwrap().status(),
        401
    );
    let snapshot = read(&f, &path).await;
    let mut approve = choice(&snapshot, "approve");
    approve["note"] = "Verified manually".into();
    assert_eq!(submit(&f, &foreign, &approve).await, 404);
    assert_eq!(
        submit(&f, &path.replace(gate, ids["another"].as_str().unwrap()), &approve).await,
        409
    );
    assert_eq!(
        f.http
            .post(&path)
            .header("origin", &f.origin)
            .bearer_auth(&r.token)
            .json(&approve)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    for (time, status) in [(unix_now(), 409), (unix_now() - 360, 403)] {
        let token = f
            .state
            .operator
            .open_session("other", &hennery_testkit::owner_phc(&f.state.operator), time)
            .unwrap()
            .unwrap();
        assert_eq!(
            f.http
                .post(&path)
                .header("origin", &f.origin)
                .header(
                    "cookie",
                    format!("{}={token}", hennery_kernel::operator::session_cookie_name(true))
                )
                .json(&approve)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            status
        );
    }
    let mut expired = approve.clone();
    expired["expires_at"] = (unix_now() - 1).into();
    assert_eq!(submit(&f, &path, &expired).await, 409);
    assert_eq!(submit(&f, &path, &choice(&snapshot, "hold")).await, 200);
    assert_eq!(submit(&f, &path, &approve).await, 409);
    assert_eq!(f.state.store.get_ticket(&f.hat, gate).unwrap().status, "paused");
    let mut yes = choice(&read(&f, &path).await, "approve");
    yes["note"] = "Verified manually".into();
    let (a, b) = tokio::join!(submit(&f, &path, &yes), submit(&f, &path, &yes));
    assert!(matches!((a, b), (200, 409) | (409, 200)));
    let t = f.state.store.get_ticket(&f.hat, gate).unwrap();
    assert_eq!(t.version, 3);
    let get = || {
        f.rpc(
            &r.token,
            "work_get_ticket",
            json!({"project_id":p["project_id"],"ticket_id":child}),
        )
    };
    assert_eq!(data(get().await)["projection"]["primary_reason"], "ticket.paused");
    f.state
        .store
        .update_ticket(
            &f.hat,
            gate,
            "operator",
            &serde_json::from_value(json!({"expected_version":t.version,"request_key":"reopen","status":"paused"}))
                .unwrap(),
        )
        .unwrap();
    assert_eq!(data(get().await)["projection"]["primary_reason"], "dependency.open");
    assert_eq!(submit(&f, &path, &yes).await, 409);
    let events = data(r.poll(&f, &p, &after).await);
    assert!(!events.to_string().contains("Verified manually"));
    assert!(!events.to_string().contains("nonce"));
}

#[tokio::test]
async fn worker_question_and_live_prompt_are_distinct_from_passive_waits() {
    let f = Fixture::new(None).await;
    runner(&f, "A", true);
    let base = format!("{}/api/hats/{}", f.base, f.hat);
    let list = format!("{base}/tickets?daily=true");
    let poll = format!("{base}/work/pulse");
    let ask = create(&f, "Question");
    let wait = create(&f, "Checks");
    let live = create(&f, "Permission");
    let owner = f.state.store.owner_id();
    let c = db(&f);
    f.state
        .store
        .create_session("worker", "host", "fake", "/project/A", &f.hat, None)
        .unwrap();
    for (id, status, note) in [(&ask, "blocked", "Which simulator?"), (&wait, "waiting", "Check CI")] {
        f.state
            .store
            .update_ticket(
                &f.hat,
                id,
                "session:worker",
                &serde_json::from_value(
                    json!({"expected_version":1,"request_key":id,"status":status,"next_action":note}),
                )
                .unwrap(),
            )
            .unwrap();
    }
    c.execute("INSERT INTO work_attempts(owner_id,ticket_id,generation,host_id,agent,cwd,phase,budget,question) VALUES(?1,?2,1,'host','fake','/project/A','stopped',1,'Which simulator?')",params![owner,ask]).unwrap();
    c.execute(
        "UPDATE work_tickets SET body=json_set(body,'$.status','working'),status='working' WHERE id=?1",
        [&live],
    )
    .unwrap();
    c.execute("INSERT INTO work_attempts(owner_id,ticket_id,generation,host_id,agent,cwd,phase,budget,session_id) VALUES(?1,?2,1,'host','fake','/project/A','running',1,'worker')",params![owner,live]).unwrap();
    c.execute("INSERT INTO pending(pending_id,session_id,kind,option_ids,payload,state,opened_at,owner_id) VALUES('exact','worker','permission','[]','{}','open',1,?1)",[owner]).unwrap();
    let page = read(&f, &list).await;
    assert!(!page.to_string().contains("not for the summary"));
    assert_eq!(page["inbox"]["items"].as_array().unwrap().len(), 1, "{page}");
    assert_eq!(page["inbox"]["items"][0]["id"], "exact");
    let cards = page["tickets"].as_array().unwrap();
    let question = cards.iter().find(|t| t["id"] == ask).unwrap();
    assert_eq!(question["projection"]["worker_question"], true);
    assert!(question["projection"]["last_progress_at"].is_number());
    for _ in 0..10 {
        assert_eq!(read(&f, &poll).await["pulse"], page["pulse"]);
    }
    for id in [&live, &wait] {
        assert_eq!(
            f.operator
                .get(format!("{base}/work/decisions/answer/{id}"))
                .send()
                .await
                .unwrap()
                .status(),
            409
        );
    }
    c.execute("INSERT INTO answer_queue(owner_id,pending_id,session_id,request_id,answer,submitted_at) VALUES(?1,'exact','worker','response','{}','now')",[owner]).unwrap();
    let answered = read(&f, &list).await;
    assert_eq!(answered["inbox"]["items"], json!([]));
    assert_ne!(answered["pulse"], page["pulse"]);
    assert_eq!(
        answered["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == live)
            .unwrap()["projection"]["primary_reason"],
        "wait.delivery"
    );
    let path = format!("{base}/work/decisions/answer/{ask}");
    let payload = |snap: &Value| {
        let mut p = choice(snap, "answer");
        p["note"] = "Use simulator A".into();
        p
    };
    let old = payload(&read(&f, &path).await);
    c.execute("UPDATE work_runners SET revision=revision+1", []).unwrap();
    assert_eq!(submit(&f, &path, &old).await, 409);
    let input = payload(&read(&f, &path).await);
    let (a, b) = tokio::join!(submit(&f, &path, &input), submit(&f, &path, &input));
    assert!(matches!((a, b), (200, 409) | (409, 200)), "{a} {b}");
    assert_ne!(read(&f, &poll).await["pulse"], page["pulse"]);
    let t = f.state.store.get_ticket(&f.hat, &ask).unwrap();
    assert_eq!(t.status, "queued");
    assert_eq!(t.version, 3);
    assert!(t.authority.is_empty());
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM work_ticket_history WHERE actor='operator:answer'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn proposal_handoff_is_individually_scoped_and_a_dismissal_is_final() {
    let f = Fixture::new(None).await;
    f.state
        .store
        .create_session("ask", "host", "fake", "/project/A", &f.hat, None)
        .unwrap();
    let owner = f.state.store.owner_id();
    let c = db(&f);
    c.execute("INSERT INTO work_config_proposals(owner_id,hat_id,session_id,id,project,kind,config,request_key,request_hash,turn_id)
        VALUES(?1,?2,'ask','proposal','A','categories',?3,'k','h','turn')",params![owner,f.hat,json!({"expected":{"labels":[],"milestones":[]},"change":{"kind":"label","name":"Secret","action":"create"}}).to_string()]).unwrap();
    let base = format!("{}/api/hats/{}", f.base, f.hat);
    let list = format!("{base}/tickets?daily=true");
    let page = read(&f, &list).await;
    assert_eq!(page["inbox"]["items"][0]["id"], "proposal");
    assert!(!page.to_string().contains("Secret"));
    let path = format!("{base}/work/decisions/config/proposal");
    let d = read(&f, &path).await;
    assert_eq!(d["decision"]["proposed"]["change"]["name"], "Secret");
    assert_eq!(submit(&f, &path, &choice(&d, "dismiss")).await, 200);
    assert_eq!(submit(&f, &path, &choice(&d, "accept")).await, 404);
    assert_eq!(read(&f, &list).await["inbox"]["items"], json!([]));

    c.execute("INSERT INTO work_config_proposals(owner_id,hat_id,session_id,id,project,kind,config,request_key,request_hash,turn_id)
        SELECT owner_id,hat_id,session_id,'second',project,kind,config,'second','h','turn' FROM work_config_proposals WHERE id='proposal'",[]).unwrap();
    let path = format!("{base}/work/decisions/config/second");
    let accept = choice(&read(&f, &path).await, "accept");
    assert_eq!(submit(&f, &path, &accept).await, 200);
    assert_eq!(submit(&f, &path, &accept).await, 404);
    assert_eq!(
        read(&f, &format!("{base}/ticket-categories?project=A")).await["labels"],
        json!(["Secret"])
    );
}

#[tokio::test]
async fn operator_pages_continue_without_repeating_prompts_or_reading_foreign_hats() {
    let f = Fixture::new(None).await;
    let owner = f.state.store.owner_id();
    let c = db(&f);
    let HatChange::Done(other) = f.state.hosts.create_hat("Other", None, 0).unwrap() else {
        panic!()
    };
    for (name, hat) in [
        ("first", &f.hat),
        ("second", &f.hat),
        ("third", &f.hat),
        ("fourth", &f.hat),
        ("foreign", &other.id),
    ] {
        f.state
            .store
            .create_session(name, "host", "fake", "/project/A", hat, None)
            .unwrap();
        c.execute("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<26)
            INSERT INTO work_config_proposals(owner_id,hat_id,session_id,id,project,kind,config,request_key,request_hash,turn_id)
            SELECT ?1,?2,?3,?3||i,'A','categories','{}',?3||i,'hash','turn' FROM n",params![owner,hat,name]).unwrap();
    }
    let base = format!("{}/api/hats/{}", f.base, f.hat);
    let page = read(&f, &format!("{base}/tickets?daily=true")).await;
    let first = &page["inbox"];
    assert_eq!(first["items"].as_array().unwrap().len(), 100);
    let mut url = Url::parse(&format!("{base}/work/inbox")).unwrap();
    url.query_pairs_mut()
        .append_pair("after", first["after"].as_str().unwrap());
    let last = read(&f, url.as_str()).await;
    assert_eq!(last["after"], Value::Null);
    let mut seen = std::collections::BTreeSet::new();
    for page in [first, &last] {
        for item in page["items"].as_array().unwrap() {
            assert_eq!(item["hat_id"], f.hat);
            assert!(seen.insert(item["id"].as_str().unwrap()));
        }
    }
    assert_eq!(seen.len(), 104);
}

#[tokio::test]
async fn paused_import_after_operator_start_has_a_reviewable_v4_question_even_after_the_attempt_stops() {
    let f = Fixture::new(None).await;
    runner(&f, "A", true);
    let r = Reader::new(&f).await;
    let project = r.grant(&f, 0, &["intake"]).await;
    let receipt=data(f.rpc(&r.token,"work_import",command(&project,"intake","first",json!({"tickets":[
      {"external_key":"SIM-001","title":"Implement simulator","status":"paused","description":"Import paused for review."}
    ]}))).await);
    let id = receipt["outcome"]["ticket_ids"]["SIM-001"].as_str().unwrap();
    let question = "May I implement this ticket after the paused import?";
    let store = &f.state.store;
    // Simulate the already authorised start on the stack without depending
    // on manual admission or starting an agent. The report survives closure.
    for (v, actor, state, note) in [
        (1, "operator", "queued", "Start this simulator"),
        (2, "controller", "working", "Assigned"),
        (3, "session:closed", "blocked", question),
    ] {
        store
            .update_ticket(
                &f.hat,
                id,
                actor,
                &serde_json::from_value(
                    json!({"expected_version":v,"request_key":state,"status":state,"next_action":note}),
                )
                .unwrap(),
            )
            .unwrap();
    }
    db(&f).execute("INSERT INTO work_attempts(owner_id,ticket_id,generation,host_id,agent,cwd,phase,budget,question,checkpoint) VALUES(?1,?2,1,'host','fake','/project/A','stopped',1,?3,'sensitive log')",params![store.owner_id(),id,question]).unwrap();
    let base = format!("{}/api/hats/{}", f.base, f.hat);
    let page = read(&f, &format!("{base}/tickets?daily=true")).await;
    let card = &page["tickets"][0];
    assert_eq!(card["projection"]["worker_question"], true);
    assert_eq!(card["projection"]["phase"], "stopped");
    let path = format!("{base}/work/decisions/answer/{id}");
    let review = read(&f, &path).await;
    assert_eq!(review["decision"]["version"], 4);
    assert_eq!(review["decision"]["next_action"], question);
    assert!(!review.to_string().contains("sensitive log"));
    let external = data(
        f.rpc(
            &r.token,
            "work_get_ticket",
            json!({"project_id":project["project_id"],"ticket_id":id}),
        )
        .await,
    );
    assert!(!external.to_string().contains(question));
    assert!(
        !catalogue(&f, &r.token)
            .await
            .iter()
            .any(|name| name.contains("work_answer"))
    );
    let mut answer = choice(&review, "answer");
    answer["note"] = "Implement only the simulator under the current scope.".into();
    assert_eq!(submit(&f, &path, &answer).await, 200);
    let next = store.get_ticket(&f.hat, id).unwrap();
    assert_eq!((next.version, next.status.as_str()), (5, "queued"));
    assert!(next.authority.is_empty());
}

#[tokio::test]
async fn external_grants_cannot_read_operator_origins_or_authorize_a_source() {
    let f = Fixture::new(None).await;
    runner(&f, "A", true);
    let r = Reader::new(&f).await;
    let project = r.grant(&f, 0, &["intake", "events"]).await;
    let path = format!("{}/api/hats/{}/work/origins", f.base, f.hat);
    let mut body = json!({"project":"A","url":"https://fixture.atlassian.net/browse/lab-22","request_key":"delegate",
        "action":{"kind":"delegate","title":"Synthetic task","scope":"Private scope","finish":"Fixture passes"}});
    assert_eq!(
        reqwest::Client::new()
            .post(&path)
            .header("origin", &f.origin)
            .bearer_auth(&r.token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    for url in [
        "http://fixture.atlassian.net/browse/LAB-22",
        "https://github.com/fake/widget/issues/7",
        "https://fixture.atlassian.net/browse/A-1?token=redacted",
        "https://github.com.example.org/fake/widget/issues/7",
    ] {
        let mut bad = body.clone();
        bad["url"] = url.into();
        assert_eq!(submit(&f, &path, &bad).await, 400);
    }
    let stale = f
        .state
        .operator
        .open_session(
            "stale",
            &hennery_testkit::owner_phc(&f.state.operator),
            unix_now() - 360,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        f.http
            .post(&path)
            .header("origin", &f.origin)
            .header(
                "cookie",
                format!("{}={stale}", hennery_kernel::operator::session_cookie_name(true))
            )
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let create = || f.operator.post(&path).json(&body).send();
    let (a, b) = tokio::join!(create(), create());
    let t = a.unwrap().json::<Value>().await.unwrap();
    assert_eq!(t["status"], "paused", "{t}");
    assert_eq!(t, b.unwrap().json::<Value>().await.unwrap());
    assert_eq!(t["source"]["external_id"], "fixture.atlassian.net/LAB-22");
    let id = t["id"].as_str().unwrap();
    let exec = read(
        &f,
        &format!("{}/api/hats/{}/work/tickets/{id}/execution", f.base, f.hat),
    )
    .await;
    assert_eq!(exec["attempts"], json!([]));
    assert!(exec["origin"]["checked"].is_null());
    assert_eq!(exec["origin"]["latest"]["kind"], "link");
    assert!(exec["origin"]["contract"]["profile"].is_null());
    assert_eq!(
        exec["origin"]["verification"]["availability"],
        "profile.unsupported_source"
    );
    let proof = format!("{}/api/hats/{}/work/tickets/{id}/proof", f.base, f.hat);
    let verify = json!({"project":"A","profile":"github.package_version.v1","expected":"1.0.0",
        "observer":"host","head":"a".repeat(40),"revision":"b".repeat(64),"version":1,"epoch":1,"previous":0,"request_key":"v1"});
    for url in [&proof, &format!("{proof}/1/revoke")] {
        assert_eq!(
            f.http
                .post(url)
                .header("origin", &f.origin)
                .bearer_auth(&r.token)
                .json(&verify)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            f.http
                .post(url)
                .header("origin", &f.origin)
                .header(
                    "cookie",
                    format!("{}={stale}", hennery_kernel::operator::session_cookie_name(true))
                )
                .json(&verify)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    assert_eq!(submit(&f, &proof, &verify).await, 409);
    assert_eq!(exec["origin"]["contract"]["effects"], json!([]));
    let result = data(
        f.rpc(
            &r.token,
            "work_get_ticket",
            json!({"project_id":project["project_id"],"ticket_id":id}),
        )
        .await,
    );
    assert_eq!(result["status"], "paused");
    for secret in ["atlassian", "Private scope", "observer", "contract", "verification"] {
        assert!(!result.to_string().contains(secret));
    }
    body["action"]["scope"] = "changed".into();
    assert_eq!(submit(&f, &path, &body).await, 409);
    body["request_key"] = "different".into();
    body["project"] = "B".into();
    assert_eq!(submit(&f, &path, &body).await, 409);
}
