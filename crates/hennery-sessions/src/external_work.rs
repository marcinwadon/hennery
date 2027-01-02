//! Read consent for an exact project is independent of session and source access.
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

const PROJECTS: &str = "SELECT p.id,p.hat_id,p.project,p.binding,c.revision,g.consent_id,g.cursor_key
 FROM work_project_ids p JOIN external_clients c ON c.owner_id=p.owner_id
 LEFT JOIN external_work_reads g ON g.owner_id=p.owner_id AND g.project_id=p.id AND g.client_id=c.id AND g.client_revision=c.revision
 WHERE p.owner_id=?1 AND c.id=?2 AND c.revoked_at IS NULL AND c.expires_at>unixepoch()
 AND (c.all_hats OR EXISTS(SELECT 1 FROM external_client_hats ch WHERE ch.owner_id=c.owner_id AND ch.client_id=c.id AND ch.hat_id=p.hat_id))
 AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=p.owner_id AND hat_id=p.hat_id)";

fn projects(tx: &Transaction<'_>, owner: &str, id: &str, operator: bool) -> Result<Vec<Value>> {
    let filter = if operator { "" } else { "AND g.consent_id IS NOT NULL" };
    let mut stmt = tx.prepare(&format!("{PROJECTS} {filter} ORDER BY p.hat_id,p.project"))?;
    Ok(stmt.query_map(params![owner,id],|row|{
        let mut p=json!({"project_id":row.get::<_,String>(0)?,"hat_id":row.get::<_,String>(1)?,"project":row.get::<_,String>(2)?});
        if operator {
            p["binding"]=row.get::<_,String>(3)?.into();
            p["revision"]=row.get::<_,i64>(4)?.into();
            p["consent_id"]=row.get::<_,Option<String>>(5)?.into();
        }
        Ok(p)
    })?.collect::<rusqlite::Result<_>>()?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Consent {
    project_id: String,
    binding: String,
    revision: i64,
    consent_id: Option<String>,
    allow: bool,
}

fn manage(state: &AppState, id: &str, change: Option<(Consent, Authenticated)>) -> Response {
    let result = (|| -> Result<_> {
        let mut c = state.store.conn();
        let tx = c.transaction()?;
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
            ensure!(
                current == input.consent_id && current.is_none() == input.allow,
                "stale_consent"
            );
            if input.allow {
                tx.execute("INSERT INTO external_work_reads(owner_id,client_id,project_id,client_revision,consent_id,granted_at) VALUES(?1,?2,?3,?4,?5,unixepoch())",params![owner,id,input.project_id,input.revision,uuid::Uuid::now_v7().to_string()])?;
            } else {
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

pub(crate) fn granted(state: &AppState, identity: &ExternalIdentity) -> Result<bool> {
    let c = state.store.conn();
    let owner = state.store.owner_id();
    ensure!(external_clients::live(&c, owner, identity)?, "external_unauthenticated");
    Ok(c.query_row(
        &format!("SELECT EXISTS({PROJECTS} AND g.consent_id IS NOT NULL)"),
        params![owner, identity.client.client_id],
        |r| r.get(0),
    )?)
}

pub(crate) fn tools() -> Vec<Value> {
    let string = json!({"type":"string","minLength":1,"maxLength":160});
    let cursor = json!({"type":"string","minLength":1,"maxLength":512});
    let limit = json!({"type":"integer","minimum":1,"maximum":50});
    let mut tools = vec![];
    for (name, description, mut properties, mut required) in [
        (
            "work_capabilities",
            "List explicitly granted read-only Work projects.",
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
            "Read execution and a page of acceptance criteria with their reported evidence.",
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
    let tool = tools()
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
            json!({"data":{"projects":rows,"capabilities":["read"],"max_page":50,"cursor_ttl_seconds":900,"expires_at":(!client.never_expires).then_some(client.expires_at)}}),
        );
    }
    let (hat, project, key): (String, String, Vec<u8>) = tx
        .query_row(
            &format!("{PROJECTS} AND p.id=?3 AND g.consent_id IS NOT NULL"),
            params![owner, client.client_id, args["project_id"].as_str()],
            |r| Ok((r.get(1)?, r.get(2)?, r.get(6)?)),
        )
        .optional()?
        .context("not_found")?;
    let ticket = args["ticket_id"].as_str().unwrap_or_default();
    let mut page = Page {
        key,
        name,
        target: ticket,
        version: 0,
        limit: args["limit"].as_u64().unwrap_or(25) as usize,
    };
    let read = |ids: &[&str]| crate::work_runner::projection::page(&tx, owner, &hat, ids, |h| state.hub.is_ready(h));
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
            json!({"tickets":tickets,"next_cursor":cursor})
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
                let t = state.store.get_ticket_in(&tx, &hat, ticket)?;
                let end = (start + page.limit).min(t.criteria.len());
                let facts = read(&[ticket])?;
                json!({"ticket_id":ticket,"title":t.title,"status":t.status,"manual_gate":t.manual_gate,"projection":facts[ticket],"criteria":t.criteria[start..end],"next_cursor":page.cursor(end<t.criteria.len(),end.to_string())?})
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
    fn foreign_owner_and_revoked_principal_cannot_reuse_a_cached_identity() {
        let (_dir, state, identity) = crate::external_fixture::world();
        let (_second, other, _) = crate::external_fixture::world();
        assert_ne!(state.store.owner_id(), other.store.owner_id());
        assert_eq!(
            granted(&other, &identity).unwrap_err().to_string(),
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
