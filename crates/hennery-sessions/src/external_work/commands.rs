//! Synchronous commands only. Admission, durable result and the Work facts
//! they caused share one SQLite write transaction.
use super::{Access, Scope, changes};
use crate::{
    AppState,
    external_clients::{self, ExternalIdentity},
    work_runner::project_tools,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "work_import" | "work_create_ticket" | "work_edit_ticket" | "work_operation_get"
    )
}

pub(super) fn tools(access: &Access) -> Vec<Value> {
    let id = json!({"type":"string","minLength":1,"maxLength":160});
    let tickets = project_tools::manifest_schema();
    let mut out = vec![];
    for (enabled, name, description, mut fields) in [
        (
            access.intake,
            "work_import",
            "Create paused tickets atomically. Use the intake permission ID, binding and runner revision from work_capabilities. Whole request at most 65536 bytes.",
            json!({"tickets":tickets}),
        ),
        (
            access.intake,
            "work_create_ticket",
            "Create one paused ticket with an import key. Requires intake permission.",
            json!({"fields":tickets["items"]}),
        ),
        (
            access.edit,
            "work_edit_ticket",
            "Edit next_action on an unattempted paused non-gate only. Requires edit permission.",
            json!({"ticket_id":id,"expected_version":{"type":"integer","minimum":1},"patch":{"type":"object","properties":{"next_action":{"type":"string","minLength":1,"maxLength":2048}},"required":["next_action"],"additionalProperties":false}}),
        ),
        (
            access.intake || access.edit,
            "work_operation_get",
            "Read your committed intake or edit receipt under the same permission.",
            json!({"operation_id":id}),
        ),
    ] {
        if !enabled {
            continue;
        }
        fields["project_id"] = id.clone();
        if name != "work_operation_get" {
            fields["request_key"] = id.clone();
            fields["capability_id"] = id.clone();
            fields["binding"] = id.clone();
            fields["expected_runner_revision"] = json!({"type":"integer","minimum":0});
        }
        let required = fields.as_object().unwrap().keys().collect::<Vec<_>>();
        out.push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":fields,"required":required,"additionalProperties":false}}));
    }
    out
}

fn text<'a>(args: &'a Value, name: &str, max: usize) -> Result<&'a str> {
    args[name]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0') && s.len() <= max)
        .context("invalid_arguments")
}

fn hash(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) fn invoke(state: &AppState, identity: &ExternalIdentity, name: &str, mut args: Value) -> Result<Value> {
    // Do not advertise a new command to existing read-only clients.
    let available = super::granted(state, identity)?;
    let tool = tools(&available)
        .into_iter()
        .find(|t| t["name"] == name)
        .context("unknown_tool")?;
    let fields = tool["inputSchema"]["properties"].as_object().unwrap();
    let input = args.as_object().context("invalid_arguments")?;
    ensure!(
        input.len() == fields.len() && input.keys().all(|k| fields.contains_key(k)),
        "invalid_arguments"
    );
    let store = &state.store;
    let owner = store.owner_id();
    let client = &identity.client.client_id;
    let mut conn = store.conn();
    let status = name == "work_operation_get";
    let tx = conn.transaction_with_behavior(if status {
        TransactionBehavior::Deferred
    } else {
        TransactionBehavior::Immediate
    })?;
    ensure!(
        external_clients::live(&tx, owner, identity)?,
        "external_unauthenticated"
    );
    let scope = Scope::load(&tx, owner, client, text(&args, "project_id", 160)?)?;
    if status {
        let response:String=tx.query_row("SELECT response FROM external_work_commands WHERE owner_id=?1 AND client_id=?2 AND project_id=?3 AND operation_id=?4 AND capability_id IN (?5,?6)",
            params![owner,client,scope.id,text(&args,"operation_id",160)?,scope.intake,scope.edit],|r|r.get(0)).optional()?.context("not_found")?;
        return Ok(serde_json::from_str(&response)?);
    }
    let editing = name == "work_edit_ticket";
    let cap = if editing { &scope.edit } else { &scope.intake };
    let cap = cap.as_deref().context("not_found")?;
    ensure!(cap == text(&args, "capability_id", 160)?, "not_found");
    let request = hash(text(&args, "request_key", 160)?);
    args.sort_all_objects();
    let digest = hash(serde_json::to_vec(&(name, &args))?);
    let previous: Option<(String, String, String)> = tx
        .query_row(
            "SELECT capability_id,digest,response FROM external_work_commands
       WHERE owner_id=?1 AND client_id=?2 AND project_id=?3 AND request_hash=?4",
            params![owner, client, scope.id, request],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((grant, prior, response)) = previous {
        ensure!(grant == cap && prior == digest, "request_key_conflict");
        return Ok(serde_json::from_str(&response)?);
    }
    ensure!(
        text(&args, "binding", 160)? == scope.binding
            && args["expected_runner_revision"].as_i64() == Some(scope.runner),
        "stale_revision"
    );
    let count: i64 = tx.query_row(
        "SELECT count(*) FROM external_work_commands WHERE owner_id=?1 AND client_id=?2 AND project_id=?3",
        params![owner, client, scope.id],
        |r| r.get(0),
    )?;
    ensure!(count < 4096, "operation_limit");
    let start = changes::watermark(&tx, owner, &scope)?;
    let operation = uuid::Uuid::now_v7().to_string();
    let actor = format!("external:{client}:{operation}");
    let outcome = if editing {
        let id = text(&args, "ticket_id", 160)?;
        let version = args["expected_version"]
            .as_i64()
            .filter(|v| *v > 0)
            .context("invalid_arguments")?;
        let patch = &args["patch"];
        ensure!(patch.as_object().is_some_and(|p| p.len() == 1), "invalid_arguments");
        let next = text(patch, "next_action", 2048)?;
        let (current, eligible): (i64, bool) = tx
            .query_row(
                "SELECT version,status='paused' AND NOT coalesce(json_extract(body,'$.manual_gate'),0)
          AND NOT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND ticket_id=?4)
          FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND id=?4",
                params![owner, scope.hat, scope.project, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context("not_found")?;
        ensure!(current == version, "stale_version");
        ensure!(eligible, "edit_unavailable");
        let update =
            serde_json::from_value(json!({"request_key":operation,"expected_version":version,"next_action":next}))?;
        let ticket = store.update_ticket_in(&tx, &scope.hat, id, &actor, &update)?;
        json!({"ticket_id":id,"ticket_version":ticket.version})
    } else {
        let items = if name == "work_create_ticket" {
            json!([args["fields"]])
        } else {
            args["tickets"].clone()
        };
        let tickets = serde_json::from_value(items).map_err(|_| anyhow::anyhow!("work_import_manifest"))?;
        project_tools::import(
            &tx,
            store,
            project_tools::Intake {
                hat: &scope.hat,
                project: &scope.project,
                actor: &actor,
                session_key: None,
                tickets,
                original: format!("Paused intake by connected client {client}, operation {operation}."),
            },
        )?
    };
    // An immediate writer owns the entire suffix until commit. Record a
    // direct link so paging costs one indexed lookup per event even with
    // thousands of old receipts. Readers still have to own the receipt.
    tx.execute(
        "UPDATE work_changes SET operation_id=?4
        WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND seq>?5",
        params![owner, scope.hat, scope.project, operation, start],
    )?;
    let response = json!({"data":{"v":1,"operation_id":operation,"project_id":scope.id,"tool":name,"state":"committed","outcome":outcome,"committed_at":hennery_kernel::secret::unix_now()}});
    tx.execute("INSERT INTO external_work_commands(owner_id,client_id,project_id,capability_id,tool,request_hash,digest,operation_id,response)
      VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![owner,client,scope.id,cap,name,request,digest,operation,response.to_string()])?;
    ensure!(
        external_clients::live(&tx, owner, identity)?,
        "external_unauthenticated"
    );
    tx.commit()?;
    Ok(response)
}
