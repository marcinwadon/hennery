//! External clients can answer only ordinary Work questions under an explicit
//! project grant. The domain owns eligibility, idempotency and audit facts.
use super::Scope;
use crate::{
    AppState,
    external_clients::{self, ExternalIdentity},
    work_decisions,
};
use anyhow::{Context, Result, ensure};
use rusqlite::TransactionBehavior;
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn handles(name: &str) -> bool {
    matches!(name, "work_get_question" | "work_answer")
}

pub(super) fn tools() -> Vec<Value> {
    let id = json!({"type":"string","minLength":1,"maxLength":160});
    let positive = json!({"type":"integer","minimum":1});
    vec![
        json!({
            "name":"work_get_question",
            "description":"Read the current ordinary Work question for one ticket. Requires project answer permission. Runtime permissions and other operator decisions are not available.",
            "inputSchema":{"type":"object","properties":{"project_id":id,"ticket_id":id},
            "required":["project_id","ticket_id"],"additionalProperties":false}
        }),
        json!({
            "name":"work_answer",
            "description":"Answer one current ordinary Work question without starting an attempt. Use the project binding and answer capability ID from work_capabilities and the decision ID, version and generation from work_get_question. Retry identical payloads with the same request_key.",
            "inputSchema":{"type":"object","properties":{
                "project_id":id,"binding":id,"capability_id":id,"ticket_id":id,"decision_id":id,
                "expected_version":positive,"generation":positive,
                "request_key":{"type":"string","minLength":1,"maxLength":128},
                "answer":{"type":"string","minLength":1,"maxLength":6000}
            },"required":["project_id","binding","capability_id","ticket_id","decision_id",
                "expected_version","generation","request_key","answer"],"additionalProperties":false}
        }),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    project_id: String,
    ticket_id: String,
}

fn id(value: &str) -> Result<&str> {
    ensure!(
        !value.trim().is_empty() && value.len() <= 160 && !value.contains('\0'),
        "invalid_arguments"
    );
    Ok(value)
}

fn remove_id(args: &mut Value, field: &str) -> Result<String> {
    let Value::String(value) = args
        .as_object_mut()
        .and_then(|object| object.remove(field))
        .context("invalid_arguments")?
    else {
        anyhow::bail!("invalid_arguments");
    };
    id(&value)?;
    Ok(value)
}

pub(super) fn invoke(state: &AppState, identity: &ExternalIdentity, name: &str, mut args: Value) -> Result<Value> {
    let store = &state.store;
    let owner = store.owner_id();
    let client = &identity.client.client_id;
    let mut conn = store.conn();
    if name == "work_get_question" {
        let input: Read = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
        let tx = conn.transaction()?;
        ensure!(
            external_clients::live(&tx, owner, identity)?,
            "external_unauthenticated"
        );
        let scope = Scope::load(&tx, owner, client, id(&input.project_id)?)?;
        let consent = scope.answer.as_deref().context("not_found")?;
        tx.commit()?;
        // Check the grant again outside the old read snapshot. Read the
        // question there as well so an intervening answer cannot leave a
        // stale question in the response.
        let fresh = conn.transaction()?;
        ensure!(
            external_clients::live(&fresh, owner, identity)?,
            "external_unauthenticated"
        );
        let current = Scope::load(&fresh, owner, client, &scope.id)?;
        ensure!(
            current.answer.as_deref() == Some(consent) && current.binding == scope.binding,
            "not_found"
        );
        let question =
            work_decisions::current_in(&fresh, store, &current.hat, &current.project, id(&input.ticket_id)?)?;
        return Ok(json!({"data":{"question":question}}));
    }

    let project = remove_id(&mut args, "project_id")?;
    let binding = remove_id(&mut args, "binding")?;
    let capability = remove_id(&mut args, "capability_id")?;
    id(args["ticket_id"].as_str().context("invalid_arguments")?)?;
    let answer: work_decisions::Answer =
        serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(
        external_clients::live(&tx, owner, identity)?,
        "external_unauthenticated"
    );
    let scope = Scope::load(&tx, owner, client, &project)?;
    ensure!(scope.answer.as_deref() == Some(capability.as_str()), "not_found");
    ensure!(scope.binding == binding, "stale_revision");
    let principal = format!("external:{client}");
    let result = work_decisions::answer_in(&tx, store, &scope.hat, &scope.project, answer, &principal, &capability)?;
    ensure!(
        external_clients::live(&tx, owner, identity)?,
        "external_unauthenticated"
    );
    tx.commit()?;
    Ok(json!({"data":result}))
}
