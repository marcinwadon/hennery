//! Operator inventory. Read the first page, decisions and poll fingerprint
//! in one snapshot. Never borrow a connected application's event permission.
use super::api::respond;
use crate::AppState;
use anyhow::{Result, ensure};
use axum::{
    Router,
    extract::{Path, Query, State},
    response::Response,
    routing::get,
};
use rusqlite::{Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/hats/{hat}/work/pulse", get(poll))
        .route("/api/hats/{hat}/work/inbox", get(more))
}

fn active(tx: &Transaction<'_>, owner: &str, hat: &str) -> Result<()> {
    ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM hats h WHERE owner_id=?1 AND id=?2 AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2))",params![owner,hat],|r|r.get::<_,bool>(0))?,"not_found");
    Ok(())
}

// Include A5 high watermarks where a subscription exists. Native operator
// reads also cover hats without subscribers, review dots and live prompts.
// Stream compact rows into the digest, never hash ticket bodies or secrets.
fn pulse(tx: &Transaction<'_>, s: &AppState, hat: &str) -> Result<String> {
    let owner = s.store.owner_id();
    active(tx, owner, hat)?;
    let mut h = Sha256::new();
    let mut q=tx.prepare("SELECT json_array('t',t.id,t.version,t.reviewed_version,a.generation,a.phase,a.effect_pending,a.next_check,a.runtime_pending,a.retry_after),NULL
        FROM work_tickets t LEFT JOIN work_attempts a ON a.owner_id=t.owner_id AND a.ticket_id=t.id AND a.generation=(SELECT max(generation) FROM work_attempts WHERE owner_id=?1 AND ticket_id=t.id)
        WHERE t.owner_id=?1 AND t.hat_id=?2
        UNION ALL SELECT json_array('o',ticket_id,epoch),NULL FROM work_origins WHERE owner_id=?1 AND hat_id=?2
        UNION ALL SELECT json_array('r',project,revision),host_id FROM work_runners WHERE owner_id=?1 AND hat_id=?2
        UNION ALL SELECT json_array('e',project,max(seq)),NULL FROM work_changes WHERE owner_id=?1 AND hat_id=?2 GROUP BY project
        UNION ALL SELECT json_array('c',p.id),NULL FROM work_config_proposals p JOIN sessions s ON p.owner_id=s.owner_id AND s.id=p.session_id AND s.hat_id=p.hat_id AND s.lifecycle<>'deleted' WHERE p.owner_id=?1 AND p.hat_id=?2 AND p.status='pending'
        UNION ALL SELECT json_array('p',p.session_id,p.pending_id),NULL FROM pending p JOIN sessions s ON s.id=p.session_id AND s.owner_id=p.owner_id JOIN work_attempts a ON a.session_id=s.id AND a.owner_id=s.owner_id JOIN work_tickets t ON t.id=a.ticket_id AND t.hat_id=s.hat_id AND t.owner_id=s.owner_id WHERE s.lifecycle<>'deleted' AND s.owner_id=?1 AND s.hat_id=?2 AND p.state='open' AND NOT EXISTS(SELECT 1 FROM answer_queue aq WHERE aq.owner_id=p.owner_id AND aq.session_id=p.session_id AND aq.pending_id=p.pending_id) AND a.phase IN ('starting','running')
        ORDER BY 1")?;
    let mut rows = q.query(params![owner, hat])?;
    while let Some(row) = rows.next()? {
        h.update(row.get::<_, String>(0)?);
        if let Some(host) = row.get::<_, Option<String>>(1)? {
            h.update([s.hub.is_ready(&host) as u8]);
        }
    }
    Ok(hex::encode(h.finalize()))
}

async fn poll(State(s): State<AppState>, Path(hat): Path<String>) -> Response {
    respond((|| {
        let mut conn = s.store.conn();
        let tx = conn.transaction()?;
        Ok(json!({"pulse":pulse(&tx,&s,&hat)?}))
    })())
}

#[derive(Deserialize)]
struct Continuation {
    after: String,
}
async fn more(State(s): State<AppState>, Path(hat): Path<String>, Query(q): Query<Continuation>) -> Response {
    respond((|| {
        let mut conn = s.store.conn();
        let tx = conn.transaction()?;
        active(&tx, s.store.owner_id(), &hat)?;
        inbox(&tx, s.store.owner_id(), &hat, &q.after)
    })())
}

fn inbox(tx: &Transaction<'_>, owner: &str, hat: &str, after: &str) -> Result<Value> {
    ensure!(after.len() <= 1024, "invalid");
    let mut q=tx.prepare("SELECT * FROM (
        SELECT json_array('config',p.session_id,p.id) AS cursor,'config',p.project,p.session_id,p.id,p.kind,p.created_at,NULL
        FROM work_config_proposals p JOIN sessions s ON s.owner_id=p.owner_id AND s.hat_id=p.hat_id AND s.id=p.session_id AND s.lifecycle<>'deleted'
        WHERE p.owner_id=?1 AND p.hat_id=?2 AND p.status='pending'
        UNION ALL
        SELECT json_array('runtime',p.session_id,p.pending_id),'runtime',t.project,p.session_id,p.pending_id,p.kind,coalesce(unixepoch(p.opened_at),0),t.id
        FROM work_tickets t JOIN work_attempts a ON a.owner_id=t.owner_id AND a.ticket_id=t.id AND a.phase IN ('starting','running')
        JOIN sessions s ON s.owner_id=t.owner_id AND s.hat_id=t.hat_id AND s.id=a.session_id AND s.lifecycle<>'deleted'
        JOIN pending p ON p.owner_id=s.owner_id AND p.session_id=s.id AND p.state='open' AND NOT EXISTS(SELECT 1 FROM answer_queue aq WHERE aq.owner_id=p.owner_id AND aq.session_id=p.session_id AND aq.pending_id=p.pending_id)
        WHERE t.owner_id=?1 AND t.hat_id=?2
    ) WHERE cursor>?3 ORDER BY cursor LIMIT 101")?;
    let mut rows = q.query(params![owner, hat, after])?;
    let mut items = vec![];
    let mut cursor = String::new();
    while let Some(row) = rows.next()? {
        if items.len() == 100 {
            return Ok(json!({"items":items,"after":cursor}));
        }
        cursor = row.get(0)?;
        items.push(json!({"kind":row.get::<_,String>(1)?,"hat_id":hat,"project":row.get::<_,String>(2)?,"session_id":row.get::<_,String>(3)?,"id":row.get::<_,String>(4)?,"subject":row.get::<_,String>(5)?,"at":row.get::<_,i64>(6)?,"ticket_id":row.get::<_,Option<String>>(7)?}));
    }
    Ok(json!({"items":items,"after":null}))
}

pub(crate) fn summary(s: &AppState, hat: &str, after: &str, limit: usize) -> Response {
    respond((|| {
        ensure!((1..=100).contains(&limit), "invalid");
        let mut conn = s.store.conn();
        let tx = conn.transaction()?;
        let mut page = s
            .store
            .card_page(&tx, hat, after, limit, Some(&|host| s.hub.is_ready(host)))?;
        let mut out = json!({"next_cursor":page.next_cursor});
        if after.is_empty() {
            out["pulse"] = pulse(&tx, s, hat)?.into();
            out["inbox"] = inbox(&tx, s.store.owner_id(), hat, "")?;
        }
        let mut origins = crate::work_rules::linked::page(
            &tx,
            s.store.owner_id(),
            hat,
            &page.tickets.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            false,
        )?;
        let mut summaries = Vec::new();
        for t in &mut page.tickets {
            let count = t.criteria.len();
            let proof = t
                .criteria
                .iter()
                .filter(|c| c.evidence.as_ref().is_some_and(|e| !e.trim().is_empty()))
                .count();
            let recorded = t
                .delivery
                .as_ref()
                .is_some_and(|d| d.recorded_for(t, hennery_kernel::secret::unix_now()));
            // Delivery availability and a worker's own evidence are not
            // independent verification of a remote or local outcome.
            let verified = recorded
                && t.source.is_none()
                && t.linked_sources == 0
                && t.delivery.as_ref().is_some_and(|d| d.actor.starts_with("operator"));
            t.criteria.clear();
            t.steps.clear();
            t.authority.clear();
            t.result.clear();
            t.delivery = None;
            t.description.clear();
            t.original_request.clear();
            t.next_action = t.next_action.chars().take(240).collect();
            let mut item = serde_json::to_value(&*t)?;
            let origin = origins.remove(&t.id);
            item["proof"] = json!({"total":count,"recorded":proof,"verified":verified && origin.is_none()});
            if let Some(value) = origin {
                item["origin"] = value;
            }
            summaries.push(item);
        }
        out["tickets"] = summaries.into();
        Ok(out)
    })())
}
