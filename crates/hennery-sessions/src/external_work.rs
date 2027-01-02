//! Work permissions are independent of session and source access.
mod changes;
mod commands;
mod decisions;
use crate::{
    AppState,
    external_clients::{self, ExternalIdentity},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hennery_kernel::{operator::Authenticated, secret::unix_now};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;

const PROJECTS: &str = "SELECT p.id,p.hat_id,p.project,p.binding,c.revision,g.consent_id,g.cursor_key,g.intake_id,g.edit_id,g.events_id,g.events_from,
 coalesce((SELECT revision FROM work_runners r WHERE r.owner_id=p.owner_id AND r.hat_id=p.hat_id AND r.project=p.project),0),g.answer_id,g.run_id
 FROM work_project_ids p JOIN external_clients c ON c.owner_id=p.owner_id
 LEFT JOIN external_work_reads g ON g.owner_id=p.owner_id AND g.project_id=p.id AND g.client_id=c.id AND g.client_revision=c.revision
 WHERE p.owner_id=?1 AND c.id=?2 AND c.revoked_at IS NULL AND c.expires_at>unixepoch()
 AND (c.all_hats OR EXISTS(SELECT 1 FROM external_client_hats ch WHERE ch.owner_id=c.owner_id AND ch.client_id=c.id AND ch.hat_id=p.hat_id))
 AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=p.owner_id AND hat_id=p.hat_id)";

struct Scope {
    id: String,
    hat: String,
    project: String,
    binding: String,
    key: Vec<u8>,
    intake: Option<String>,
    edit: Option<String>,
    events: Option<String>,
    events_from: i64,
    runner: i64,
    answer: Option<String>,
    run: Option<String>,
}

impl Scope {
    fn load(tx: &Transaction<'_>, owner: &str, client: &str, id: &str) -> Result<Self> {
        tx.query_row(
            &format!("{PROJECTS} AND p.id=?3 AND g.consent_id IS NOT NULL"),
            params![owner, client, id],
            |r| {
                Ok(Self {
                    id: r.get(0)?,
                    hat: r.get(1)?,
                    project: r.get(2)?,
                    binding: r.get(3)?,
                    key: r.get(6)?,
                    intake: r.get(7)?,
                    edit: r.get(8)?,
                    events: r.get(9)?,
                    events_from: r.get(10)?,
                    runner: r.get(11)?,
                    answer: r.get(12)?,
                    run: r.get(13)?,
                })
            },
        )
        .optional()?
        .context("not_found")
    }
}

fn projects(tx: &Transaction<'_>, owner: &str, id: &str, operator: bool) -> Result<Vec<Value>> {
    let filter = if operator { "" } else { "AND g.consent_id IS NOT NULL" };
    let mut stmt = tx.prepare(&format!("{PROJECTS} {filter} ORDER BY p.hat_id,p.project"))?;
    let rows = stmt.query_map(params![owner, id], |row| {
        let mut p = json!({
            "project_id": row.get::<_, String>(0)?,
            "hat_id": row.get::<_, String>(1)?,
            "project": row.get::<_, String>(2)?,
        });
        let mut permissions = serde_json::Map::new();
        for (index, cap) in [(7, "intake"), (8, "edit"), (9, "events"), (12, "answer"), (13, "run")] {
            if let Some(grant) = row.get::<_, Option<String>>(index)? {
                permissions.insert(cap.into(), grant.into());
            }
        }
        // Keep the original three-field project rows for read-only apps.
        if operator || !permissions.is_empty() {
            p["permissions"] = Value::Object(permissions);
            p["binding"] = row.get::<_, String>(3)?.into();
            p["runner_revision"] = row.get::<_, i64>(11)?.into();
        }
        if operator {
            p["revision"] = row.get::<_, i64>(4)?.into();
            p["consent_id"] = row.get::<_, Option<String>>(5)?.into();
        }
        Ok(p)
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Consent {
    project_id: String,
    binding: String,
    revision: i64,
    consent_id: Option<String>,
    allow: bool,
    #[serde(default)]
    capability: Option<String>,
}

fn manage(state: &AppState, id: &str, change: Option<(Consent, Authenticated)>) -> Response {
    let result = (|| -> Result<_> {
        let mut c = state.store.conn();
        let tx = c.transaction_with_behavior(if change.is_some() {
            rusqlite::TransactionBehavior::Immediate
        } else {
            rusqlite::TransactionBehavior::Deferred
        })?;
        let owner = state.store.owner_id();
        if let Some((input, actor)) = change {
            crate::work_runner::require_fresh(&tx, owner, &actor)?;
            let current = tx
                .query_row(
                    &format!("{PROJECTS} AND p.id=?3 AND p.binding=?4 AND c.revision=?5"),
                    params![owner, id, input.project_id, input.binding, input.revision],
                    |row| row.get::<_, Option<String>>(5),
                )
                .optional()?
                .context("stale_consent")?;
            ensure!(current == input.consent_id, "stale_consent");
            if let Some(cap) = input.capability {
                let scope =
                    Scope::load(&tx, owner, id, &input.project_id).map_err(|_| anyhow::anyhow!("stale_consent"))?;
                let mut intake = scope.intake.clone();
                let mut edit = scope.edit.clone();
                let mut events = scope.events.clone();
                let mut answer = scope.answer.clone();
                let mut run = scope.run.clone();
                let mut start = scope.events_from;
                let slot = match cap.as_str() {
                    "intake" => &mut intake,
                    "edit" => &mut edit,
                    "answer" => &mut answer,
                    "run" => &mut run,
                    "events" => {
                        start = changes::watermark(&tx, owner, &scope)?;
                        &mut events
                    }
                    _ => anyhow::bail!("stale_consent"),
                };
                ensure!(slot.is_none() == input.allow, "stale_consent");
                *slot = input.allow.then(|| uuid::Uuid::now_v7().to_string());
                tx.execute(
                    "UPDATE external_work_reads SET intake_id=?4,edit_id=?5,events_id=?6,events_from=?7,consent_id=?8,answer_id=?9,run_id=?10
                    WHERE owner_id=?1 AND client_id=?2 AND project_id=?3",
                    params![
                        owner,
                        id,
                        input.project_id,
                        intake,
                        edit,
                        events,
                        start,
                        uuid::Uuid::now_v7().to_string(),
                        answer,
                        run,
                    ],
                )?;
            } else if input.allow {
                ensure!(current.is_none(), "stale_consent");
                tx.execute("INSERT INTO external_work_reads(owner_id,client_id,project_id,client_revision,consent_id,granted_at) VALUES(?1,?2,?3,?4,?5,unixepoch())",params![owner,id,input.project_id,input.revision,uuid::Uuid::now_v7().to_string()])?;
            } else {
                ensure!(current.is_some(), "stale_consent");
                // Stale forms (including an old Allow POST) must not resurrect access.
                tx.execute(
                    "UPDATE work_project_ids SET binding=lower(hex(randomblob(16))) WHERE owner_id=?1 AND id=?2",
                    params![owner, input.project_id],
                )?;
                tx.execute(
                    "DELETE FROM external_work_reads WHERE owner_id=?1 AND client_id=?2 AND project_id=?3",
                    params![owner, id, input.project_id],
                )?;
            }
        }
        let rows = projects(&tx, owner, id, true)?;
        tx.commit()?;
        Ok(rows)
    })();
    match result {
        Ok(rows) => ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(rows)).into_response(),
        Err(e) if e.to_string() == "step_up" => hennery_kernel::auth::step_up_required(),
        Err(e) if e.to_string() == "stale_consent" => {
            crate::api::error(StatusCode::CONFLICT, "stale_consent", "Reload the project list")
        }
        Err(e) => crate::api::internal(e),
    }
}
pub(crate) async fn list(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    manage(&state, &id, None)
}
pub(crate) async fn consent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    axum::Extension(actor): axum::Extension<Authenticated>,
    hennery_kernel::json::ApiJson(input): hennery_kernel::json::ApiJson<Consent>,
) -> Response {
    manage(&state, &id, Some((input, actor)))
}

fn command_granted(state: &AppState, identity: &ExternalIdentity, name: &str) -> Result<bool> {
    let mut c = state.store.conn();
    let tx = c.transaction()?;
    let owner = state.store.owner_id();
    ensure!(
        external_clients::live(&tx, owner, identity)?,
        "external_unauthenticated"
    );
    let rows = projects(&tx, owner, &identity.client.client_id, false)?;
    let any = |cap: &str| rows.iter().any(|row| row["permissions"][cap].is_string());
    Ok(match name {
        "work_import" | "work_create_ticket" => any("intake"),
        "work_edit_ticket" => any("edit"),
        "work_run_ticket" => any("run"),
        "work_operation_get" => any("intake") || any("edit") || any("run"),
        _ => false,
    })
}

/// A durable Work reservation can wait for asynchronous host probes. Recheck
/// the originating connection and project permission at the attach and prompt
/// handoff, before the worker can act. An already delivered turn is unaffected.
pub(crate) fn run_handoff_allowed_in(tx: &Transaction<'_>, owner: &str, ticket: &str, generation: i64) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT NOT EXISTS(
            SELECT 1 FROM work_manual_runs m
            WHERE m.owner_id=?1 AND m.ticket_id=?2 AND m.generation=?3 AND m.actor LIKE 'external:%'
            AND NOT EXISTS(
                SELECT 1 FROM external_work_commands o
                JOIN external_clients c ON c.owner_id=o.owner_id AND c.id=o.client_id
                JOIN work_project_ids p ON p.owner_id=o.owner_id AND p.id=o.project_id
                JOIN external_work_reads g ON g.owner_id=o.owner_id AND g.client_id=o.client_id
                    AND g.project_id=o.project_id AND g.client_revision=c.revision AND g.run_id=o.capability_id
                JOIN work_runners r ON r.owner_id=p.owner_id AND r.hat_id=p.hat_id AND r.project=p.project
                WHERE o.owner_id=m.owner_id AND o.operation_id=m.request_key AND o.tool='work_run_ticket'
                  AND m.actor='external:'||o.client_id||':'||o.operation_id
                  AND p.hat_id=m.hat_id AND p.project=m.project AND m.runner_revision=r.revision
                  AND c.revoked_at IS NULL AND c.expires_at>unixepoch()
                  AND (c.all_hats OR EXISTS(SELECT 1 FROM external_client_hats ch
                      WHERE ch.owner_id=c.owner_id AND ch.client_id=c.id AND ch.hat_id=p.hat_id))
            )
        )",
        params![owner, ticket, generation],
        |r| r.get(0),
    )?)
}

/// Clients can snapshot tools before the first project consent. Publish only
/// static schemas here. Every invocation resolves the live client and grant.
pub(crate) fn tools() -> Vec<Value> {
    let mut tools = read_tools();
    tools.extend(commands::tools());
    tools.extend(decisions::tools());
    tools
}

fn read_tools() -> Vec<Value> {
    let string = json!({"type":"string","minLength":1,"maxLength":160});
    let cursor = json!({"type":"string","minLength":1,"maxLength":512});
    let limit = json!({"type":"integer","minimum":1,"maximum":50});
    let mut tools = vec![];
    for (name, description, mut properties, mut required) in [
        (
            "work_capabilities",
            "Check current Work projects, permissions and command fences before using Work. No project read grant returns not_found.",
            json!({}),
            vec![],
        ),
        (
            "work_list_tickets",
            "Page ticket summaries or look up one exact import key without a cursor.",
            json!({"external_key":string,"after":cursor,"limit":limit}),
            vec![],
        ),
        (
            "work_get_ticket",
            "Read execution, in-project prerequisites and a page of acceptance criteria with their reported evidence.",
            json!({"ticket_id":string,"after":cursor,"limit":limit}),
            vec!["ticket_id"],
        ),
        (
            "work_list_attempts",
            "Read newest attempts first without session content.",
            json!({"ticket_id":string,"before":cursor,"limit":limit}),
            vec!["ticket_id"],
        ),
        (
            "work_list_proposals",
            "Read proposal IDs, kinds and decision states only.",
            json!({"after":cursor,"limit":limit}),
            vec![],
        ),
        (
            "work_proposal_get",
            "Read a configuration proposal decision without its payload.",
            json!({"proposal_id":string}),
            vec!["proposal_id"],
        ),
    ] {
        if name != "work_capabilities" {
            properties["project_id"] = string.clone();
            required.push("project_id");
        }
        tools.push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}));
    }
    tools.push(json!({"name":"work_changes","description":"Poll project changes from the first ticket page snapshot_cursor. Advance with next_cursor even at the tail. On resync_required restart the snapshot.","inputSchema":{"type":"object","properties":{"project_id":string,"after":cursor,"limit":limit},"required":["project_id","after"],"additionalProperties":false}}));
    tools
}

// The key belongs to one consent. Removing and granting access again rotates it.
// Bind the keyset anchor to the tool, target and (for criteria) ticket version.
struct Page<'a> {
    key: Vec<u8>,
    name: &'a str,
    target: &'a str,
    version: i64,
    limit: usize,
}
impl Page<'_> {
    fn mac(&self, body: &str) -> Result<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key)?;
        mac.update(&serde_json::to_vec(&(self.name, self.target, self.version, body))?);
        Ok(mac)
    }
    fn anchor(&self, args: &Value) -> Result<String> {
        let Some(token) = args.get("after").or_else(|| args.get("before")) else {
            return Ok(String::new());
        };
        let (body, tag) = token
            .as_str()
            .and_then(|s| s.split_once('.'))
            .context("invalid_arguments")?;
        self.mac(body)?
            .verify_slice(&B64.decode(tag).ok().context("invalid_arguments")?)
            .ok()
            .context("invalid_arguments")?;
        let (expires, anchor): (i64, String) = serde_json::from_slice(&B64.decode(body)?)?;
        ensure!(expires > unix_now(), "invalid_arguments");
        Ok(anchor)
    }
    fn cursor(&self, more: bool, anchor: String) -> Result<Option<String>> {
        if !more {
            return Ok(None);
        }
        let body = B64.encode(serde_json::to_vec(&(unix_now() + 900, anchor))?);
        let tag = B64.encode(self.mac(&body)?.finalize().into_bytes());
        Ok(Some(format!("{body}.{tag}")))
    }
}

pub(crate) fn invoke(state: &AppState, identity: &ExternalIdentity, name: &str, args: Value) -> Result<Value> {
    if decisions::handles(name) {
        return decisions::invoke(state, identity, name, args);
    }
    if commands::handles(name) {
        return commands::invoke(state, identity, name, args);
    }
    let tool = read_tools()
        .into_iter()
        .find(|t| t["name"] == name)
        .context("unknown_tool")?;
    let schema = &tool["inputSchema"];
    let input = args.as_object().context("invalid_arguments")?;
    for (key, value) in input {
        let field = &schema["properties"][key];
        ensure!(
            !field.is_null()
                && if key == "limit" {
                    value.as_u64().is_some_and(|n| (1..=50).contains(&n))
                } else {
                    value.as_str().is_some_and(|v| {
                        !v.is_empty()
                            && !v.contains('\0')
                            && v.len() <= field["maxLength"].as_u64().unwrap_or_default() as usize
                    })
                },
            "invalid_arguments"
        );
    }
    for field in schema["required"].as_array().unwrap() {
        ensure!(input.contains_key(field.as_str().unwrap()), "invalid_arguments");
    }
    let owner = state.store.owner_id();
    let client = &identity.client;
    let mut conn = state.store.conn();
    let tx = conn.transaction()?;
    ensure!(
        external_clients::live(&tx, owner, identity)?,
        "external_unauthenticated"
    );
    if name == "work_capabilities" {
        let rows = projects(&tx, owner, &client.client_id, false)?;
        ensure!(!rows.is_empty(), "not_found");
        return Ok(
            json!({"data":{"projects":rows,"capabilities":["read"],"max_page":50,"cursor_ttl_seconds":900,"max_request_bytes":crate::external_mcp::MAX_BODY,"native_manifest_max_bytes":524288,"max_import_tickets":128,"max_command_receipts":4096,"staged_upload":false,"schema_version":1,"expires_at":(!client.never_expires).then_some(client.expires_at)}}),
        );
    }
    let scope = Scope::load(
        &tx,
        owner,
        &client.client_id,
        args["project_id"].as_str().context("invalid_arguments")?,
    )?;
    let (hat, project, key) = (&scope.hat, &scope.project, scope.key.clone());
    if name == "work_changes" {
        let data = changes::read(&tx, owner, &client.client_id, &scope, &args)?;
        tx.commit()?;
        // Drop the read snapshot before checking for concurrent revocation.
        let fresh = conn.transaction()?;
        ensure!(
            external_clients::live(&fresh, owner, identity)?,
            "external_unauthenticated"
        );
        let current = Scope::load(&fresh, owner, &client.client_id, &scope.id)?;
        ensure!(
            current.events == scope.events
                && current.intake == scope.intake
                && current.edit == scope.edit
                && current.run == scope.run,
            "not_found"
        );
        return Ok(json!({"data":data}));
    }
    let ticket = args["ticket_id"].as_str().unwrap_or_default();
    let mut page = Page {
        key,
        name,
        target: ticket,
        version: 0,
        limit: args["limit"].as_u64().unwrap_or(25) as usize,
    };
    let read = |ids: &[&str]| crate::work_runner::projection::page(&tx, owner, hat, ids, |h| state.hub.is_ready(h));
    let data = match name {
        "work_list_tickets" => {
            let key = args["external_key"].as_str();
            ensure!(key.is_none() || !input.contains_key("after"), "invalid_arguments");
            let mut stmt=tx.prepare("SELECT t.id,json_extract(t.body,'$.title'),t.status FROM work_tickets t
                WHERE t.owner_id=?1 AND t.hat_id=?2 AND t.project=?3 AND t.id>?4
                AND (?5 IS NULL OR t.id=(SELECT ticket_id FROM work_import_keys WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND external_key=?5))
                ORDER BY t.id LIMIT ?6")?;
            let mut rows = stmt
                .query_map(
                    params![owner, hat, project, page.anchor(&args)?, key, page.limit as i64 + 1],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let more = rows.len() > page.limit;
            rows.truncate(page.limit);
            let mut facts = read(&rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>())?;
            let cursor = page.cursor(more, rows.last().map(|r| r.0.clone()).unwrap_or_default())?;
            let tickets=rows.into_iter().map(|(id,title,status)|json!({"ticket_id":id,"title":title,"status":status,"projection":facts.remove(&id)})).collect::<Vec<_>>();
            let mut out = json!({"tickets":tickets,"next_cursor":cursor});
            if scope.events.is_some() && key.is_none() && !input.contains_key("after") {
                out["snapshot_cursor"] = changes::snapshot(&tx, owner, &scope)?;
            }
            out
        }
        "work_get_ticket" | "work_list_attempts" => {
            let version: i64 = tx
                .query_row(
                    "SELECT version FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND id=?4",
                    params![owner, hat, project, ticket],
                    |r| r.get(0),
                )
                .optional()?
                .context("not_found")?;
            if name == "work_get_ticket" {
                page.version = version;
                let anchor = page.anchor(&args)?;
                let start = if anchor.is_empty() { 0 } else { anchor.parse::<usize>()? };
                let t = state.store.get_ticket_in(&tx, hat, ticket)?;
                let end = (start + page.limit).min(t.criteria.len());
                let facts = read(&[ticket])?;
                let mut dependencies = tx.prepare(
                    "SELECT p.id,p.status,k.external_key FROM work_ticket_dependencies d
                     JOIN work_tickets p ON p.owner_id=d.owner_id AND p.hat_id=d.hat_id AND p.id=d.dependency_id
                     LEFT JOIN work_import_keys k ON k.owner_id=p.owner_id AND k.hat_id=p.hat_id
                       AND k.project=p.project AND k.ticket_id=p.id
                     WHERE d.owner_id=?1 AND d.hat_id=?2 AND d.ticket_id=?3 AND p.project=?4
                     ORDER BY p.id LIMIT 128",
                )?;
                let dependencies = dependencies.query_map(params![owner, hat, ticket, project], |r| {
                    Ok(json!({"ticket_id":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?,"external_key":r.get::<_,Option<String>>(2)?}))
                })?.collect::<rusqlite::Result<Vec<_>>>()?;
                json!({"ticket_id":ticket,"title":t.title,"status":t.status,"manual_gate":t.manual_gate,"projection":facts[ticket],"criteria":t.criteria[start..end],"dependencies":dependencies,"next_cursor":page.cursor(end<t.criteria.len(),end.to_string())?})
            } else {
                let anchor = page.anchor(&args)?;
                let before = if anchor.is_empty() { i64::MAX } else { anchor.parse()? };
                let mut stmt=tx.prepare("SELECT generation,phase,started_at,coalesce(next_check,retry_after),agent FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 AND generation<?3 ORDER BY generation DESC LIMIT ?4")?;
                let mut attempts=stmt.query_map(params![owner,ticket,before,page.limit as i64+1],|r|Ok(json!({"generation":r.get::<_,i64>(0)?,"phase":r.get::<_,String>(1)?,"started_at":r.get::<_,i64>(2)?,"next_check":r.get::<_,Option<i64>>(3)?,"agent":r.get::<_,String>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                let more = attempts.len() > page.limit;
                attempts.truncate(page.limit);
                json!({"attempts":attempts,"next_cursor":page.cursor(more,attempts.last().map(|a|a["generation"].to_string()).unwrap_or_default())?})
            }
        }
        "work_proposal_get" | "work_list_proposals" => {
            let mut stmt=tx.prepare("SELECT p.id,p.kind,p.status FROM work_config_proposals p
                JOIN sessions s ON s.owner_id=p.owner_id AND s.id=p.session_id AND s.hat_id=p.hat_id AND s.lifecycle<>'deleted'
                WHERE p.owner_id=?1 AND p.hat_id=?2 AND p.project=?3 AND p.id>?4 AND (?5 IS NULL OR p.id=?5) ORDER BY p.id LIMIT ?6")?;
            let mut rows=stmt.query_map(params![owner,hat,project,page.anchor(&args)?,args["proposal_id"].as_str(),page.limit as i64+1],|r|Ok(json!({"proposal_id":r.get::<_,String>(0)?,"kind":r.get::<_,String>(1)?,"status":r.get::<_,String>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            if name == "work_proposal_get" {
                rows.pop().context("not_found")?
            } else {
                let more = rows.len() > page.limit;
                rows.truncate(page.limit);
                json!({"proposals":rows,"next_cursor":page.cursor(more,rows.last().and_then(|p|p["proposal_id"].as_str()).unwrap_or_default().into())?})
            }
        }
        _ => anyhow::bail!("unknown_tool"),
    };
    ensure!(
        external_clients::live(&tx, owner, identity)?,
        "external_unauthenticated"
    );
    Ok(json!({"data":data}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrading_a_read_grant_preserves_only_read_and_its_existing_key() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("migration.db");
        let mut conn = hennery_kernel::db::open(&db).unwrap();
        let owner = hennery_kernel::db::kernel_owner(&mut conn).unwrap();
        hennery_kernel::db::migrate(&mut conn, crate::store::MIGRATIONS).unwrap();
        hennery_kernel::db::migrate_component(&mut conn, crate::work_runner::COMPONENT, crate::work_runner::MIGRATIONS)
            .unwrap();
        let old = &[include_str!("external_work.sql")];
        hennery_kernel::db::migrate_component(&mut conn, "external_work", old).unwrap();
        let hat: String = conn
            .query_row("SELECT id FROM hats WHERE owner_id=?1 LIMIT 1", [&owner], |r| r.get(0))
            .unwrap();
        conn.execute("INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency) VALUES(?1,?2,'lab','host','fake','/lab',0,1)",params![owner,hat]).unwrap();
        conn.execute("INSERT INTO external_clients(owner_id,id,label,hat_id,token_hash,read_metadata,existing_sessions,revision,expires_at,read_transcript,control_sessions) VALUES(?1,'client','reader',?2,'x',0,0,1,9999999999,0,0)",params![owner,hat]).unwrap();
        conn.execute("INSERT INTO external_work_reads(owner_id,client_id,project_id,client_revision,consent_id,granted_at,cursor_key)
           SELECT ?1,'client',id,1,'original',1,X'0011' FROM work_project_ids WHERE owner_id=?1",[&owner]).unwrap();
        drop(conn);
        let store = crate::store::Store::open(&db).unwrap();
        let mut c = store.conn();
        assert!(c.query_row("SELECT consent_id='original' AND cursor_key=X'0011' AND intake_id IS NULL AND edit_id IS NULL AND events_id IS NULL AND answer_id IS NULL
          FROM external_work_reads WHERE owner_id=?1",[&owner],|r|r.get::<_,bool>(0)).unwrap());
        hennery_kernel::db::migrate_component(&mut c, "external_work", old).unwrap();
    }

    #[test]
    fn foreign_owner_and_revoked_principal_cannot_reuse_a_cached_identity() {
        let (_dir, state, identity) = crate::external_fixture::world();
        let (_second, other, _) = crate::external_fixture::world();
        assert_ne!(state.store.owner_id(), other.store.owner_id());
        assert_eq!(
            command_granted(&other, &identity, "work_run_ticket")
                .unwrap_err()
                .to_string(),
            "external_unauthenticated"
        );
        state.store.revoke_external_client(&identity.client.client_id).unwrap();
        assert_eq!(
            invoke(&state, &identity, "work_capabilities", json!({}))
                .unwrap_err()
                .to_string(),
            "external_unauthenticated"
        );
    }

    #[test]
    fn cursor_is_bound_to_consent_tool_version_target_and_expiry() {
        let mut p = Page {
            key: vec![1; 32],
            name: "work_get_ticket",
            target: "one",
            version: 1,
            limit: 1,
        };
        let args = json!({"after":p.cursor(true,"1".into()).unwrap()});
        assert_eq!(p.anchor(&args).unwrap(), "1");
        p.version = 2;
        assert!(p.anchor(&args).is_err());
        p.version = 1;
        p.name = "work_list_attempts";
        assert!(p.anchor(&args).is_err());
        p.name = "work_get_ticket";
        p.target = "another";
        assert!(p.anchor(&args).is_err());
        p.target = "one";
        p.key = vec![2; 32];
        assert!(p.anchor(&args).is_err());
        let body = B64.encode(serde_json::to_vec(&(unix_now() - 1, "1")).unwrap());
        let tag = B64.encode(p.mac(&body).unwrap().finalize().into_bytes());
        assert!(p.anchor(&json!({"after":format!("{body}.{tag}")})).is_err());
    }
}
