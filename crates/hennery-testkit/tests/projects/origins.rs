use super::*;
use hennery_proto::github::WorkGithubRead;
use serde_json::Value;

fn delegate(path: &str, key: &str) -> Value {
    json!({"request_key":key,"project":"Lab","url":format!("https://github.com/Fake/Widget/{path}/7"),"observer":HOST,
        "action":{"kind":"delegate","title":"Test simulator","scope":"Use the fixture","finish":"Both tests pass"}})
}
async fn probe(host: &mut ScriptedHost) -> (String, WorkGithubRead) {
    let CollectorFrame::WorkGithubRead {
        request_id,
        read,
        variables,
    } = host.next().await
    else {
        panic!("expected exact read")
    };
    assert_eq!(variables["o"], "fake");
    assert_eq!(variables["r"], "widget");
    assert!(matches!(
        read,
        WorkGithubRead::Issue { number: 7 } | WorkGithubRead::Pull { number: 7 }
    ));
    (request_id, read)
}
async fn reply(host: &mut ScriptedHost, body: &str, head: &str, at: &str) {
    let (request_id, read) = probe(host).await;
    let url = "https://github.com/Fake/Widget/pull/7";
    let result = match read {
        WorkGithubRead::Issue { .. } => {
            json!({"html_url":url,"node_id":"PR_node","number":7,"title":"Source title","body":body,
            "state":"open","assignees":[{"login":"bot"}],"labels":[],"updated_at":at,"pull_request":{}})
        }
        _ => {
            json!({"data":{"repository":{"pullRequest":{"number":7,"title":"Source title","body":body,"url":url,"updatedAt":at,
            "state":"OPEN","reviewDecision":null,"headRefOid":head.repeat(40),"commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"SUCCESS"}}}]}}}}})
        }
    };
    host.send(&HostFrame::WorkGithubResult { request_id, result }).await;
}
const AT: &str = "2026-01-10T01:00:00Z";

#[tokio::test]
async fn aliases_use_only_exact_reads_and_refresh_never_applies_a_stale_head() {
    let c = Collector::start().await;
    let mut host = ScriptedHost::connect(&c, Capabilities(vec![Capability::WorkGithubRead]), vec![]).await;
    let hat = default_hat(&c);
    let list = format!("/api/hats/{hat}/tickets?daily=true");
    let url = format!("http://{}/api/hats/{hat}/work/origins", c.addr);
    let client = client(&c);
    let post = |v: Value| {
        let builder = client.post(&url).json(&v);
        tokio::spawn(async move {
            let response = builder.send().await.unwrap();
            (response.status().as_u16(), response.json::<Value>().await.unwrap())
        })
    };
    let hennery_kernel::hats::HatChange::Done(other) = c.state.hosts.create_hat("Other", None, 0).unwrap() else {
        panic!()
    };
    let wrong = format!("http://{}/api/hats/{}/work/origins", c.addr, other.id);
    assert_eq!(
        client
            .post(wrong)
            .json(&delegate("issues", "x"))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(get(&c, &list).await.1["tickets"], json!([]));
    // An inventory returned to an exact probe is not a delegation.
    let malformed = post(delegate("issues", "unexpected-inventory"));
    let (request_id, kind) = probe(&mut host).await;
    assert_eq!(kind, WorkGithubRead::Issue { number: 7 });
    let unrelated = (100..200)
        .map(|number| json!({"number":number,"title":"Other"}))
        .collect::<Vec<_>>();
    host.send(&HostFrame::WorkGithubResult {
        request_id,
        result: json!({"items":unrelated}),
    })
    .await;
    assert_eq!(malformed.await.unwrap().0, 502);
    assert_eq!(get(&c, &list).await.1["tickets"], json!([]));
    let a = post(delegate("issues", "one"));
    let b = post(delegate("pull", "two"));
    for _ in 0..4 {
        reply(&mut host, "private requirements", "a", AT).await;
    }
    let (status, t) = a.await.unwrap();
    assert_eq!(status, 200, "{t}");
    assert_eq!(t["status"], "paused");
    assert_eq!(t["description"], "Use the fixture");
    assert_eq!(t["source"]["url"], "https://github.com/fake/widget/pull/7");
    assert_eq!(b.await.unwrap().1["id"], t["id"]);
    assert_eq!(post(delegate("issues", "one")).await.unwrap().1["id"], t["id"]);
    assert_eq!(post(delegate("pull", "one")).await.unwrap().0, 409);
    let page = get(&c, &list).await.1;
    assert_eq!(page["tickets"].as_array().unwrap().len(), 1);
    assert!(!page.to_string().contains("private requirements"));
    let id = t["id"].as_str().unwrap();
    let path = format!("/api/hats/{hat}/work/tickets/{id}/execution");
    assert_eq!(get(&c, &path.replace(&hat, &other.id)).await.0, 404);
    let first = get(&c, &path).await.1;
    assert_eq!(first["attempts"], json!([]));
    assert_eq!(first["origin"]["latest"]["checks"], "SUCCESS");
    assert_eq!(first["origin"]["proof"], "unverified");
    assert_eq!(
        first["origin"]["verification"]["availability"],
        "profile.host_unsupported"
    );
    assert_eq!(first["origin"]["proof_reason"], "proof.no_attestation");
    let refresh = |epoch: i64, key: &str| {
        json!({"project":"Lab","observer":HOST,"url":t["source"]["url"],"request_key":key,
        "action":{"kind":"refresh","ticket_id":id,"epoch":epoch}})
    };
    let mut wrong = refresh(1, "bad");
    wrong["project"] = "Sibling".into();
    assert_eq!(post(wrong).await.unwrap().0, 409);
    let fail = post(refresh(1, "partial"));
    reply(&mut host, "private requirements", "a", AT).await;
    let (request_id, _) = probe(&mut host).await;
    host.send(&HostFrame::WorkGithubResult {
        request_id,
        result: json!({"errors":[{"message":"secret"}]}),
    })
    .await;
    assert_eq!(fail.await.unwrap().0, 200);
    let partial = get(&c, &path).await.1;
    assert_eq!(partial["origin"]["problem"], "incomplete");
    assert_eq!(partial["origin"]["checked"], first["origin"]["checked"]);
    assert_eq!(partial["origin"]["latest"], first["origin"]["latest"]);
    assert!(!partial.to_string().contains("secret"));
    let slow = post(refresh(2, "late"));
    reply(&mut host, "private requirements", "a", AT).await;
    let (request_id, _) = probe(&mut host).await;
    let fast = post(refresh(2, "early"));
    for _ in 0..2 {
        reply(&mut host, "changed", "b", "2026-01-11T01:00:00Z").await;
    }
    assert_eq!(fast.await.unwrap().0, 200);
    host.send(&HostFrame::WorkGithubResult {
        request_id,
        result: json!({}),
    })
    .await;
    assert_eq!(slow.await.unwrap().0, 409);
    assert_eq!(post(refresh(2, "early")).await.unwrap().0, 200);
    let changed = get(&c, &list).await.1;
    assert_eq!(changed["tickets"][0]["origin"]["proof_reason"], "source.changed");
    let old = post(refresh(3, "old"));
    for _ in 0..2 {
        reply(&mut host, "private requirements", "a", AT).await;
    }
    assert_eq!(old.await.unwrap().0, 200);
    let last = get(&c, &path).await.1;
    assert_eq!(last["origin"]["problem"], "older_revision");
    assert_eq!(last["origin"]["proof_reason"], "source.stale");
    assert_eq!(last["origin"]["changes"], json!(["body", "head"]));
    assert_eq!(last["origin"]["baseline"], first["origin"]["latest"]);
    assert_eq!(last["origin"]["latest"]["head"], "b".repeat(40));
    assert_eq!(last["origin"]["contract"]["head"], "a".repeat(40));
    assert_eq!(last["attempts"], json!([]));
    assert_ne!(get(&c, &list).await.1["pulse"], page["pulse"]);
}

#[tokio::test]
async fn issue_read_rechecks_observer_after_socket_reply() {
    let c = Collector::start().await;
    let mut host = ScriptedHost::connect(&c, Capabilities(vec![Capability::WorkGithubRead]), vec![]).await;
    let hat = default_hat(&c);
    let url = format!("http://{}/api/hats/{hat}/work/origins", c.addr);
    let client = client(&c);
    let post = |v: Value| {
        let builder = client.post(&url).json(&v);
        tokio::spawn(async move { builder.send().await.unwrap() })
    };
    let create = post(delegate("issues", "first"));
    let (request_id, kind) = probe(&mut host).await;
    assert_eq!(kind, WorkGithubRead::Issue { number: 7 });
    let mut issue = json!({"html_url":"https://github.com/Fake/Widget/issues/7","node_id":"I_7","number":7,
        "title":"external title","body":null,"state":"open","assignees":[],"labels":[],"updated_at":AT});
    host.send(&HostFrame::WorkGithubResult {
        request_id,
        result: issue.clone(),
    })
    .await;
    let ticket = create.await.unwrap().json::<Value>().await.unwrap();
    let id = ticket["id"].as_str().unwrap();
    let path = format!("/api/hats/{hat}/work/tickets/{id}/execution");
    assert_eq!(get(&c, &path).await.1["origin"]["latest"]["kind"], "issue");
    let refresh = post(
        json!({"project":"Lab","url":ticket["source"]["url"],"observer":HOST,"request_key":"refresh",
        "action":{"kind":"refresh","ticket_id":id,"epoch":1}}),
    );
    let (request_id, _) = probe(&mut host).await;
    c.state.hosts.revoke(HOST, 100).unwrap();
    issue["title"] = "withdrawn".into();
    host.send(&HostFrame::WorkGithubResult {
        request_id,
        result: issue,
    })
    .await;
    assert_eq!(refresh.await.unwrap().status(), 409);
    let snapshot = get(&c, &path).await.1;
    assert_eq!(snapshot["origin"]["epoch"], 1);
    assert!(!snapshot.to_string().contains("withdrawn"));
}

async fn proof_reply(host: &mut ScriptedHost) -> (String, Value) {
    let CollectorFrame::WorkGithubRead {
        request_id,
        read:
            WorkGithubRead::PackageVersion {
                number,
                head,
                expected,
                binding,
            },
        variables,
    } = host.next().await
    else {
        panic!("expected a version probe")
    };
    assert_eq!(variables, json!({"o":"fake","r":"widget"}));
    assert_eq!((number, expected.as_str()), (7, "1.2.3"));
    assert_eq!(head, "a".repeat(40));
    (
        request_id,
        json!({"binding":binding,"repository":"fake/widget","number":number,"head":head,
        "base":"b".repeat(40),"tree":"c".repeat(40),"blob":"d".repeat(40),"sha256":"e".repeat(64),"passed":true}),
    )
}

#[tokio::test]
async fn scoped_predicate_is_fenced_at_each_read_and_does_not_complete_or_launch_work() {
    let c = Collector::start().await;
    let mut host = ScriptedHost::connect(
        &c,
        Capabilities(vec![Capability::WorkGithubRead, Capability::WorkPackageVersionV1]),
        vec![],
    )
    .await;
    let hat = default_hat(&c);
    let base = format!("http://{}/api/hats/{hat}/work", c.addr);
    let http = client(&c);
    let mut input = delegate("pull", "source");
    input["action"]["finish"] = "Package version is 1.2.3".into();
    let create = http.post(format!("{base}/origins")).json(&input);
    let task = tokio::spawn(async move { create.send().await.unwrap().json::<Value>().await.unwrap() });
    for _ in 0..2 {
        reply(&mut host, "scope", "a", AT).await;
    }
    let ticket = task.await.unwrap();
    let id = ticket["id"].as_str().unwrap();
    let path = format!("/api/hats/{hat}/work/tickets/{id}/execution");
    let url = format!("{base}/tickets/{id}/proof");
    let scope = get(&c, &path).await.1;
    let o = &scope["origin"];
    assert_eq!(o["verification"]["availability"], "ready", "{o}");
    assert_eq!(o["verification"]["launch"], false);
    let request = |previous: i64, key: &str| {
        json!({"project":"Lab","version":ticket["version"],"epoch":1,
        "revision":o["latest"]["revision"],"head":o["latest"]["head"],"observer":HOST,"profile":"github.package_version.v1",
        "expected":"1.2.3","previous":previous,"request_key":key})
    };
    let post = |v: Value| {
        let builder = http.post(&url).json(&v);
        tokio::spawn(async move {
            let response = builder.send().await.unwrap();
            (response.status().as_u16(), response.json::<Value>().await.unwrap())
        })
    };
    let cmd = request(0, "first");
    let mut restricted = cmd.clone();
    restricted["profile"] = json!("github.npm_lock_version.v1");
    assert_eq!(
        o["verification"]["isolated"]["availability"],
        "profile.isolation_unavailable"
    );
    assert_eq!(post(restricted).await.unwrap().0, 409);
    for (field, val) in [
        ("observer", "other"),
        ("head", "stale"),
        ("revision", "other"),
        ("project", "other"),
        ("profile", "full_access"),
        ("command", "npm test"),
        ("credentials", "all"),
        ("path", "../package.json"),
    ] {
        let mut bad = cmd.clone();
        bad[field] = val.into();
        assert!([400, 409, 422].contains(&post(bad).await.unwrap().0), "{field}");
    }
    let hennery_kernel::hats::HatChange::Done(other) = c.state.hosts.create_hat("Other", None, 0).unwrap() else {
        panic!()
    };
    assert_eq!(
        http.post(url.replace(&hat, &other.id))
            .json(&cmd)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        reqwest::Client::new()
            .post(&url)
            .json(&cmd)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        reqwest::Client::new()
            .post(&url)
            .header("origin", hennery_testkit::PUBLIC_URL)
            .json(&cmd)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let pending = post(cmd.clone());
    let (request_id, result) = proof_reply(&mut host).await;
    let live = post(cmd.clone()).await.unwrap().1;
    assert_eq!(live["state"], "proof.running");
    assert_eq!(post(request(0, "race")).await.unwrap().0, 409);
    let seq = live["sequence"].as_i64().unwrap();
    let revoke = format!("{url}/{seq}/revoke");
    for _ in 0..2 {
        assert_eq!(http.post(&revoke).json(&json!({})).send().await.unwrap().status(), 200);
    }
    host.send(&HostFrame::WorkGithubResult { request_id, result }).await;
    assert_eq!(pending.await.unwrap().0, 409);
    assert_eq!(post(cmd.clone()).await.unwrap().1["state"], "proof.revoked");

    let limited = post(request(seq, "limited"));
    let (request_id, _) = proof_reply(&mut host).await;
    host.send(&HostFrame::Error {
        request_id,
        code: "source_limit".into(),
        message: "private diagnostics".into(),
    })
    .await;
    let waiting = limited.await.unwrap().1;
    assert_eq!(waiting["state"], "wait.provider_limit");
    assert!(!waiting.to_string().contains("private diagnostics"));
    let invalid = post(request(waiting["sequence"].as_i64().unwrap(), "foreign"));
    let (request_id, mut result) = proof_reply(&mut host).await;
    result["head"] = "f".repeat(40).into();
    host.send(&HostFrame::WorkGithubResult { request_id, result }).await;
    let refused = invalid.await.unwrap().1;
    assert_eq!(refused["state"], "profile.checkout_unavailable");
    assert!(refused.get("evidence").is_none());

    let latest = request(refused["sequence"].as_i64().unwrap(), "verified");
    let verify = post(latest.clone());
    let (request_id, result) = proof_reply(&mut host).await;
    host.send(&HostFrame::WorkGithubResult {
        request_id,
        result: result.clone(),
    })
    .await;
    for _ in 0..2 {
        reply(&mut host, "scope", "a", AT).await;
    }
    let proof = verify.await.unwrap().1;
    assert_eq!(proof["state"], "criterion.passed", "{proof}");
    assert_eq!(proof["evidence"], result);
    assert_eq!(post(latest).await.unwrap().1, proof);
    assert_eq!(post(cmd).await.unwrap().0, 409);
    let exec = get(&c, &path).await.1;
    assert_eq!(exec["attempts"], json!([]));
    assert_eq!(exec["origin"]["verification"], proof);
    assert_eq!(exec["origin"]["proof"], "unverified");
    assert_eq!(
        get(&c, &format!("/api/hats/{hat}/tickets/{id}")).await.1["status"],
        "paused"
    );
    let list = get(&c, &format!("/api/hats/{hat}/tickets?daily=true")).await.1;
    assert!(!list.to_string().contains(&"e".repeat(64)));
    assert_eq!(list["tickets"][0]["proof"]["verified"], false);

    let db = rusqlite::Connection::open(c._dir.path().join("hennery.db")).unwrap();
    db.execute(
        "UPDATE work_profile_checks SET expires=unixepoch()-1 WHERE ticket_id=?1",
        [id],
    )
    .unwrap();
    let expired = get(&c, &path).await.1;
    assert_eq!(expired["origin"]["verification"]["state"], "proof.expired");
    assert!(expired["origin"]["verification"].get("evidence").is_none());
    let changed = post(request(proof["sequence"].as_i64().unwrap(), "changed"));
    let (request_id, result) = proof_reply(&mut host).await;
    host.send(&HostFrame::WorkGithubResult { request_id, result }).await;
    for _ in 0..2 {
        reply(&mut host, "scope", "f", "2026-01-11T01:00:00Z").await;
    }
    let stale = changed.await.unwrap().1;
    assert_eq!(stale["state"], "proof.stale");
    assert_eq!(stale["availability"], "source.changed");
    assert!(stale.get("evidence").is_none());
    assert_eq!(get(&c, &path).await.1["origin"]["latest"]["head"], "f".repeat(40));
}

#[tokio::test]
async fn isolated_check_rejects_downgrade_and_cancels_the_exact_probe_on_expiry() {
    let c = Collector::start().await;
    let mut host = ScriptedHost::connect(
        &c,
        Capabilities(vec![
            Capability::WorkGithubRead,
            Capability::WorkPackageVersionV1,
            Capability::WorkIsolatedLockV1,
        ]),
        vec![],
    )
    .await;
    let hat = default_hat(&c);
    let base = format!("http://{}/api/hats/{hat}/work", c.addr);
    let http = client(&c);
    let create = http.post(format!("{base}/origins")).json(&delegate("pull", "isolated"));
    let task = tokio::spawn(async move { create.send().await.unwrap().json::<Value>().await.unwrap() });
    for _ in 0..2 {
        reply(&mut host, "scope", "a", AT).await;
    }
    let ticket = task.await.unwrap();
    let id = ticket["id"].as_str().unwrap();
    let path = format!("/api/hats/{hat}/work/tickets/{id}/execution");
    let url = format!("{base}/tickets/{id}/proof");
    let o = get(&c, &path).await.1["origin"].clone();
    assert_eq!(o["verification"]["isolated"]["availability"], "ready");
    let mut cmd = json!({"project":"Lab","version":ticket["version"],"epoch":1,
        "revision":o["latest"]["revision"],"head":o["latest"]["head"],"observer":HOST,"profile":"github.npm_lock_version.v1",
        "expected":"1.2.3","previous":0,"request_key":"check"});
    for (field, val) in [
        ("command", "npm test"),
        ("host", "alternate"),
        ("credential", "all"),
        ("network", "allow"),
        ("path", "/tmp"),
        ("observer", "other"),
        ("head", &"c".repeat(40)),
    ] {
        let mut bad = cmd.clone();
        bad[field] = json!(val);
        assert!(matches!(
            http.post(&url).json(&bad).send().await.unwrap().status().as_u16(),
            400 | 409 | 422
        ));
    }
    let db = rusqlite::Connection::open(c._dir.path().join("hennery.db")).unwrap();
    for index in 0..3 {
        cmd["request_key"] = json!(format!("check-{index}"));
        let send = http.post(&url).json(&cmd);
        let pending = tokio::spawn(async move { send.send().await.unwrap() });
        let CollectorFrame::WorkGithubRead {
            request_id,
            read:
                WorkGithubRead::IsolatedLock {
                    binding,
                    head,
                    number,
                    expected,
                    expires,
                },
            variables,
        } = host.next().await
        else {
            panic!("expected isolated probe")
        };
        let running = get(&c, &path).await.1["origin"]["verification"].clone();
        assert_eq!(running["binding"], binding);
        assert_eq!(running["expires"], expires);
        assert_eq!(running["state"], "proof.running");
        assert_eq!(variables, json!({"o":"fake","r":"widget"}));
        assert_eq!(expected, "1.2.3");
        cmd["previous"] = running["sequence"].clone();
        let mut result = json!({"binding":binding,"repository":"fake/widget","number":number,"head":head,
            "base":"b".repeat(40),"tree":"c".repeat(40),"blob":"d".repeat(40),"sha256":"e".repeat(64),"passed":true});
        if index == 2 {
            db.execute(
                "UPDATE work_profile_checks SET expires=unixepoch()-1 WHERE ticket_id=?1",
                [id],
            )
            .unwrap();
            let cancel = tokio::time::timeout(Duration::from_secs(5), host.next()).await.unwrap();
            assert_eq!(
                cancel,
                CollectorFrame::CancelWorkCheck {
                    request_id: request_id.clone()
                }
            );
            assert_eq!(pending.await.unwrap().status(), 409);
            host.send(&HostFrame::WorkGithubResult { request_id, result }).await;
            let exec = get(&c, &path).await.1;
            assert_eq!(exec["attempts"], json!([]));
            assert_eq!(exec["origin"]["verification"]["state"], "proof.expired");
            assert!(exec["origin"]["verification"].get("evidence").is_none());
            break;
        }
        if index == 1 {
            result["isolated"] =
                json!({"command":"unapproved","lock_blob":"e".repeat(40),"lock_sha256":"a".repeat(64)});
        }
        host.send(&HostFrame::WorkGithubResult { request_id, result }).await;
        let denied = pending.await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(denied["state"], "profile.checkout_unavailable");
        assert!(denied.get("evidence").is_none());
    }
}
