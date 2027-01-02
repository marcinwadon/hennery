//! A pull subscription. Pages are hints to re-read durable state. The first
//! list page and watermark share a snapshot, so mutations during pagination
//! are caught by draining from that initial watermark.
use super::{Page, Scope};
use anyhow::{Context, Result, ensure};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

pub(super) fn watermark(tx: &Transaction<'_>, owner: &str, s: &Scope) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT coalesce(max(seq),0) FROM work_changes WHERE owner_id=?1 AND hat_id=?2 AND project=?3",
        params![owner, s.hat, s.project],
        |r| r.get(0),
    )?)
}

fn subscription(s: &Scope) -> Result<Page<'_>> {
    Ok(Page {
        key: s.key.clone(),
        name: "work_changes",
        target: s.events.as_deref().context("not_found")?,
        version: s.events_from,
        limit: 50,
    })
}

pub(super) fn snapshot(tx: &Transaction<'_>, owner: &str, s: &Scope) -> Result<Value> {
    Ok(json!(
        subscription(s)?.cursor(true, watermark(tx, owner, s)?.to_string())?
    ))
}

pub(super) fn read(tx: &Transaction<'_>, owner: &str, client: &str, s: &Scope, args: &Value) -> Result<Value> {
    let page = subscription(s)?;
    let after = page
        .anchor(args)
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .context("resync_required")?;
    let high = watermark(tx, owner, s)?;
    ensure!(
        after >= s.events_from && after <= high && high - after <= 4096,
        "resync_required"
    );
    let limit = args["limit"].as_i64().unwrap_or(25);
    let mut stmt = tx.prepare(
        "SELECT e.seq,e.kind,e.reason,e.ticket_id,e.version,e.generation,e.proposal_id,e.occurred_at,c.operation_id
         FROM work_changes e LEFT JOIN external_work_commands c
           ON c.owner_id=e.owner_id AND c.client_id=?4 AND c.project_id=?5
           AND c.capability_id IN (?6,?7,?8) AND c.operation_id=e.operation_id
         WHERE e.owner_id=?1 AND e.hat_id=?2 AND e.project=?3 AND e.seq>?9 ORDER BY e.seq LIMIT ?10",
    )?;
    let mut last = after;
    let mut gap = false;
    let events = stmt
        .query_map(
            params![
                owner, s.hat, s.project, client, s.id, s.intake, s.edit, s.run, after, limit
            ],
            |r| {
                let seq: i64 = r.get(0)?;
                gap |= seq != last + 1;
                last = seq;
                Ok(json!({
                    "sequence": seq,
                    "event_id": format!("{}:{seq}", s.id),
                    "kind": r.get::<_, String>(1)?,
                    "reason": r.get::<_, String>(2)?,
                    "ticket_id": r.get::<_, Option<String>>(3)?,
                    "ticket_version": r.get::<_, Option<i64>>(4)?,
                    "generation": r.get::<_, Option<i64>>(5)?,
                    "proposal_id": r.get::<_, Option<String>>(6)?,
                    "occurred_at": r.get::<_, i64>(7)?,
                    "operation_id": r.get::<_, Option<String>>(8)?,
                }))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        !gap && (last == high || events.len() == limit as usize),
        "resync_required"
    );
    Ok(json!({"v":1,"events":events,"has_more":last<high,"next_cursor":page.cursor(true,last.to_string())?}))
}
