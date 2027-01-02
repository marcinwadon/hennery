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
