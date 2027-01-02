use super::intake::Reader;
use super::*;

async fn definitions(f: &Fixture, reader: &Reader, modern: bool) -> Vec<Value> {
    let mut request = f
        .http
        .post(format!("{}/mcp/external/hennery", f.base))
        .bearer_auth(&reader.token)
        .header("accept", "application/json, text/event-stream");
    let mut params = json!({});
    if modern {
        request = request
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "tools/list");
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
    }
    let response = request
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":params}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value = response.json().await.unwrap();
    body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["name"].as_str().unwrap().starts_with("work_"))
        .cloned()
        .collect()
}

async fn snapshot(f: &Fixture, reader: &Reader, phase: &str) -> Vec<Value> {
    let tools = definitions(f, reader, false).await;
    assert_eq!(tools, definitions(f, reader, true).await);
    assert_eq!(tools.len(), 14, "{phase}");
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        let write = matches!(
            name,
            "work_import" | "work_create_ticket" | "work_edit_ticket" | "work_run_ticket" | "work_answer"
        );
        assert_eq!(tool["annotations"]["readOnlyHint"], !write, "{name}");
        if matches!(name, "work_run_ticket" | "work_answer") {
            assert_eq!(tool["annotations"]["destructiveHint"], true);
            assert_eq!(tool["annotations"]["openWorldHint"], true);
        }
    }
    tools
}

#[tokio::test]
async fn cached_work_catalogue_and_live_grants_across_oauth_refresh() {
    let f = Fixture::new(None).await;
    let seed = f
        .operator
        .post(format!("{}/api/hats/{}/tickets", f.base, f.hat))
        .json(&json!({"project":"Catalog lab","title":"Synthetic ticket","request_key":"seed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(seed.status(), 200);
    let client = f.client().await;
    let pending = f.pending(&client).await;
    let approved: Value = f.operator.post(format!("{}/api/external-oauth/consent",f.base))
        .json(&json!({"request_id":pending,"allow":true,"scope":{"all_hats":true,"all_hosts":true},"read_metadata":true,"expires_in_days":7}))
        .send().await.unwrap().json().await.unwrap();
    let callback = Url::parse(approved["redirect_uri"].as_str().unwrap()).unwrap();
    let code = callback.query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string();
    let oauth = f.token(&client, &code).await;
    let token = oauth["access_token"].as_str().unwrap().to_owned();
    let info = data(f.rpc(&token, "hennery_capabilities", json!({})).await);
    assert_eq!(info["scope"]["all_hats"], true);
    assert_eq!(info["scope"]["all_hosts"], true);
    let path = format!(
        "{}/api/external-clients/{}/work",
        f.base,
        info["client_id"].as_str().unwrap()
    );
    let mut reader = Reader { token, path };
    let project = &reader.projects(&f).await[0];
    let list = json!({"project_id":project["project_id"]});
    let before = snapshot(&f, &reader, "pregrant").await;
    let metadata = serde_json::to_string(&before).unwrap();
    for hidden in [
        "Catalog lab",
        "Synthetic ticket",
        project["project_id"].as_str().unwrap(),
        project["binding"].as_str().unwrap(),
        &f.hat,
    ] {
        assert!(!metadata.contains(hidden));
    }
    let names = before
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        names,
        std::collections::BTreeSet::from([
            "work_capabilities",
            "work_list_tickets",
            "work_get_ticket",
            "work_list_attempts",
            "work_list_proposals",
            "work_proposal_get",
            "work_changes",
            "work_import",
            "work_create_ticket",
            "work_edit_ticket",
            "work_run_ticket",
            "work_operation_get",
            "work_get_question",
            "work_answer",
        ])
    );
    denied(f.rpc(&reader.token, "work_capabilities", json!({})).await, "not_found");
    denied(
        f.rpc(&reader.token, "work_list_tickets", list.clone()).await,
        "not_found",
    );
    let row = reader.grant(&f, 0, &[]).await;
    assert_eq!(row["project_id"], list["project_id"]);
    assert_eq!(before, snapshot(&f, &reader, "read").await);
    let other = Reader::new(&f).await;
    assert_eq!(before, snapshot(&f, &other, "unrelated client").await);
    denied(
        f.rpc(&other.token, "work_list_tickets", list.clone()).await,
        "not_found",
    );
    assert_eq!(
        data(f.rpc(&reader.token, "work_list_tickets", list.clone()).await)["tickets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    reader.change(&f, 0, "answer", true).await;
    assert_eq!(before, snapshot(&f, &reader, "read+answer").await);
    let project = reader.change(&f, 0, "intake", true).await;
    let create = intake::command(
        &project,
        "intake",
        "once",
        json!({"fields":{"external_key":"K1","title":"Paused"}}),
    );
    assert_eq!(before, snapshot(&f, &reader, "read+answer+intake").await);
    let receipt = data(f.rpc(&reader.token, "work_create_ticket", create.clone()).await);
    assert_eq!(receipt["state"], "committed");
    let refresh: Value = f
        .http
        .post(format!("{}/oauth/external/token", f.base))
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &client),
            ("resource", &f.resource()),
            ("refresh_token", oauth["refresh_token"].as_str().unwrap()),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    reader.token = refresh["access_token"].as_str().unwrap().to_owned();
    assert_eq!(before, snapshot(&f, &reader, "OAuth refresh").await);
    assert_eq!(
        receipt,
        data(f.rpc(&reader.token, "work_create_ticket", create.clone()).await)
    );
    let caps = data(f.rpc(&reader.token, "work_capabilities", json!({})).await);
    assert!(caps["projects"][0]["permissions"]["answer"].is_string());
    reader.change(&f, 0, "read", false).await;
    assert_eq!(before, snapshot(&f, &reader, "revoked").await);
    denied(f.rpc(&reader.token, "work_capabilities", json!({})).await, "not_found");
    denied(f.rpc(&reader.token, "work_list_tickets", list).await, "not_found");
    assert_eq!(
        f.rpc(&reader.token, "work_create_ticket", create.clone()).await["error"]["message"],
        "unknown_tool"
    );
    let new = reader.grant(&f, 0, &["intake"]).await;
    assert_ne!(new["permissions"]["intake"], project["permissions"]["intake"]);
    denied(f.rpc(&reader.token, "work_create_ticket", create).await, "not_found");
    assert_eq!(before, snapshot(&f, &reader, "regranted").await);
    let revoked = f
        .operator
        .delete(reader.path.strip_suffix("/work").unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 204);
    let response = f
        .http
        .post(format!("{}/mcp/external/hennery", f.base))
        .bearer_auth(&reader.token)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
}
