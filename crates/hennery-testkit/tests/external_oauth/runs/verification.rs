use super::*;
use hennery_proto::github::WorkGithubRead;

const URL: &str = "https://github.com/fake/widget/pull/42";
const AT: &str = "2026-01-10T01:00:00Z";
fn pull(approval: &str) -> Value {
    let head = "a".repeat(40);
    let page = |nodes: Vec<Value>| json!({"pageInfo":{"hasNextPage":false},"totalCount":nodes.len(),"nodes":nodes});
    json!({"data":{"repository":{"pullRequest":{"number":42,"id":"P42","title":"Synthetic","body":"Private description","url":URL,"updatedAt":AT,
        "state":"OPEN","isDraft":false,"reviewDecision":"APPROVED","headRefOid":head,
        "commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"SUCCESS"}}}]},
        "proofHead":{"nodes":[{"commit":{"oid":head,"statusCheckRollup":{"state":"SUCCESS","contexts":page(vec![
            json!({"id":"tests","__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"})])}}}]},
        "proofThreads":page(vec![]),"latestOpinionatedReviews":page(vec![json!({"id":"approval","state":"APPROVED","commit":{"oid":approval}})])
    }}}})
}
async fn probe(host: &mut WorkerHost, expected: WorkGithubRead) -> tokio::sync::oneshot::Sender<Value> {
    let (read, reply) = tokio::time::timeout(Duration::from_secs(8), host.probes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read, expected);
    reply
}
async fn exercise(revoke: bool) {
    let f = Fixture::with_work_bridge().await;
    let root = runner(&f, true).await;
    let client = Reader::scoped(&f, root.to_str().unwrap()).await;
    initialize(&f, &client).await;
    let project = client.grant(&f, 0, &[]).await;
    let mut host = ready(&f, &root).await;
    let api = format!("{}/api/hats/{}/work", f.base, f.hat);
    let origins = format!("{api}/origins");
    let head = "a".repeat(40);
    let create=f.operator.post(&origins).json(&json!({"project":"A","url":URL,"observer":"host","request_key":"delegate-checked",
        "action":{"kind":"delegate","verify_on_finish":true,"title":"Test","scope":"Check the fixture","finish":"CI and approval"}})).send();
    let (response, ()) = tokio::join!(create, async {
        probe(&mut host,WorkGithubRead::Issue{number:42}).await.send(json!({"html_url":URL,"node_id":"P42","number":42,
            "title":"Synthetic","body":"Private description","state":"open","assignees":[],"labels":[],"updated_at":AT,"pull_request":{}})).unwrap();
        probe(&mut host, WorkGithubRead::Pull { number: 42 })
            .await
            .send(pull(&head))
            .unwrap();
    });
    let t = response.unwrap().json::<Value>().await.unwrap();
    assert_eq!(t["status"], "paused", "{t}");
    let id = &t["id"];
    let path = format!("{api}/tickets/{}", id.as_str().unwrap());
    let execution = || async {
        f.operator
            .get(format!("{path}/execution"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    assert_eq!(execution().await["origin"]["provider_state"], "github.head_passed");
    let result = f
        .operator
        .post(format!("{path}/run"))
        .json(&json!({"expected_version":t["version"],"runner_revision":1,"request_key":"begin"}))
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 200);
    hennery_sessions::work_runner::start(&f.state);
    for generation in 1..=2 {
        wait_attempt(&f, &client, &project, id, generation, "running").await;
        let token = tokio::time::timeout(Duration::from_secs(5), host.prompts.recv())
            .await
            .unwrap()
            .unwrap();
        let current = worker_request(&f, &token, "work_current", json!({})).await;
        assert!(!current.to_string().contains("Private description"));
        assert_eq!(current["source_snapshot"]["finish_check"]["revoked"], false);
        let args = json!({"outcome":"done","request_key":"finished","expected_version":current["ticket"]["version"],
            "observed_head":head,"result":"Worker claims success","note":"All green","criteria":[{"text":"CI and approval","evidence":"Worker said so"}]});
        let send = || {
            f.http.post(format!("{}/mcp/builtin/work",f.base)).bearer_auth(&token)
            .header("accept","application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"work_report","arguments":args}})).send()
        };
        let (response, ()) = tokio::join!(send(), async {
            let reply = probe(&mut host, WorkGithubRead::Pull { number: 42 }).await;
            if revoke {
                let revoked = f
                    .operator
                    .post(&origins)
                    .json(
                        &json!({"project":"A","url":URL,"observer":"host","request_key":"withdraw",
                    "action":{"kind":"revoke_checks","ticket_id":id,"epoch":1}}),
                    )
                    .send()
                    .await
                    .unwrap();
                assert_eq!(revoked.status(), 200);
            }
            reply
                .send(pull(&if generation == 1 && !revoke {
                    "b".repeat(40)
                } else {
                    head.clone()
                }))
                .unwrap();
        });
        let result = &response.unwrap().json::<Value>().await.unwrap()["result"];
        let detail = execution().await;
        if revoke {
            assert_eq!(result["isError"], true, "{result}");
            assert_eq!(detail["origin"]["finish_check"]["revoked"], true);
            assert_ne!(detail["attempts"][0]["outcome_check"]["state"], "passed");
            assert_eq!(
                worker_request(&f, &token, "work_current", json!({})).await["ticket"]["status"],
                "working"
            );
            return;
        }
        let outcome = &result["structuredContent"];
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(detail["attempts"][0]["outcome_check"], outcome["outcome_check"]);
        assert_eq!(outcome["outcome_check"]["head"], head);
        assert_eq!(outcome["outcome_check"]["observed_head"], head);
        assert_eq!(outcome["outcome_check"]["revision"].as_str().unwrap().len(), 64);
        if generation == 1 {
            assert_eq!(outcome["status"], "waiting");
            assert_eq!(detail["origin"]["provider_state"], "github.stale");
            assert!(outcome["result"].as_str().unwrap().is_empty());
            assert_eq!(outcome["feedback"]["reason"], "review");
            assert_eq!(outcome["outcome_check"]["review"], "wrong_head");
            wait_attempt(&f, &client, &project, id, 1, "stopped").await;
            db(&f)
                .execute(
                    "UPDATE work_attempts SET next_check=unixepoch()-1 WHERE ticket_id=?1",
                    [id.as_str().unwrap()],
                )
                .unwrap();
        } else {
            assert_eq!(outcome["status"], "done");
            assert_eq!(outcome["outcome_check"]["state"], "passed");
            assert_eq!(detail["origin"]["proof"], "unverified");
        }
    }
}

#[tokio::test]
async fn live_pull_check_refuses_an_old_approval_then_accepts_exact_evidence() {
    exercise(false).await;
}

#[tokio::test]
async fn withdrawing_during_the_probe_prevents_completion() {
    exercise(true).await;
}
