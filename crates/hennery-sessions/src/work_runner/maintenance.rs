//! Owner-wide operator interlock for Work admission during maintenance.
//! Existing issued turns may finish. Other sessions are outside this gate.
use super::{api, change};
use crate::{AppState, store::Store};
use anyhow::{Result, ensure};
use axum::{Extension, Router, extract::State, handler::Handler, middleware, response::Response, routing::get};
use hennery_kernel::{auth, json::ApiJson, operator::Authenticated};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/work/maintenance",
        get(read).post(write.layer(middleware::from_fn(auth::require_step_up))),
    )
}

pub(super) fn state(c: &Connection, o: &str) -> Result<(i64, bool)> {
    Ok(c.query_row(
        "SELECT revision,draining FROM work_maintenance WHERE owner_id=?1 ORDER BY revision DESC LIMIT 1",
        [o],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .unwrap_or((0, false)))
}

pub(crate) fn draining(c: &Connection, o: &str) -> Result<bool> {
    Ok(state(c, o)?.1)
}

// The writer lock orders this against both attach and prompt handoff.
// A complete mailbox snapshot may return a lost prompt to the queue
// after drain began. Recheck on each reconciliation as well.
pub(super) fn park_unsent(tx: &Transaction<'_>, store: &Store) -> Result<()> {
    let o = store.owner_id();
    if !draining(tx, o)? {
        return Ok(());
    }
    let mut q = tx.prepare(
        "SELECT t.hat_id,t.id,a.session_id FROM work_tickets t
        JOIN work_attempts a ON a.owner_id=t.owner_id AND a.ticket_id=t.id
        JOIN session_operations op ON op.owner_id=a.owner_id AND op.operation_id=a.session_id
        WHERE t.owner_id=?1 AND t.status='working' AND a.phase IN ('starting','running')
        AND op.turn_id IS NULL AND a.effect_pending=0",
    )?;
    let rows = q
        .query_map([o], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(q);
    for (hat, id, session) in rows {
        store.fail_operator_item_in(tx, &session, "work_assignment_changed")?;
        let t = store.get_ticket_in(tx, &hat, &id)?;
        change(
            store,
            tx,
            &t,
            "paused",
            "Maintenance stopped the initial handoff. Review before Run now.",
        )?;
    }
    Ok(())
}

fn status(tx: &Transaction<'_>, o: &str) -> Result<Value> {
    let (revision, draining) = state(tx, o)?;
    let (starting,running,stopping,unverified,effects,prompts):(i64,i64,i64,i64,i64,i64)=tx.query_row(
        "SELECT count(*) FILTER(WHERE a.phase IN ('reserved','starting')),
          count(*) FILTER(WHERE a.phase='running'),count(*) FILTER(WHERE a.phase='stopping'),
          count(*) FILTER(WHERE a.phase='stopping' AND a.stopping_since<=unixepoch()-180),
          count(*) FILTER(WHERE a.effect_pending=1),
          count(*) FILTER(WHERE q.state IN ('queued','waiting_config','awaiting_reconciliation'))
          FROM work_attempts a LEFT JOIN session_dispatch_queue q ON q.owner_id=a.owner_id AND q.operation_id=a.session_id
          WHERE a.owner_id=?1",[o],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)))?;
    let (queued,waiting,blocked,plans):(i64,i64,i64,i64)=tx.query_row(
        "SELECT count(*) FILTER(WHERE status='queued'),count(*) FILTER(WHERE status='waiting'),
          count(*) FILTER(WHERE status='blocked'),(SELECT count(*) FROM work_pilot_runs WHERE owner_id=?1 AND stopped IS NULL)
          FROM work_tickets WHERE owner_id=?1",[o],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    Ok(
        json!({"revision":revision,"draining":draining,"queued":queued,"waiting":waiting,"blocked":blocked,
        "plans":plans,"starting":starting,"running":running,"stopping":stopping,"verify_stop":unverified,
        "pending_effects":effects,"pending_prompts":prompts,
        "rollout_ready":draining && starting+running+stopping+effects+prompts==0}),
    )
}

async fn read(State(s): State<AppState>) -> Response {
    let mut response = api::respond((|| {
        let mut c = s.store.conn();
        let tx = c.transaction()?;
        status(&tx, s.store.owner_id())
    })());
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    expected_revision: i64,
    draining: bool,
    request_key: String,
}
async fn write(
    State(s): State<AppState>,
    Extension(a): Extension<Authenticated>,
    ApiJson(cmd): ApiJson<Command>,
) -> Response {
    api::respond((|| {
        let mut c = s.store.conn();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let o = s.store.owner_id();
        api::require_fresh(&tx, o, &a)?;
        ensure!(super::project_tools::bounded(&cmd.request_key, 160), "invalid");
        let (revision, draining) = state(&tx, o)?;
        if let Some((v, d, principal)) = tx
            .query_row(
                "SELECT revision,draining,principal FROM work_maintenance WHERE owner_id=?1 AND request_key=?2",
                params![o, cmd.request_key],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?
        {
            ensure!(
                v == revision && v - 1 == cmd.expected_revision && d == cmd.draining && principal == a.session_id,
                "conflict"
            );
            return status(&tx, o);
        }
        ensure!(
            cmd.expected_revision == revision && cmd.draining != draining,
            "conflict"
        );
        if draining {
            ensure!(status(&tx, o)?["rollout_ready"] == true, "conflict");
        }
        tx.execute(
            "INSERT INTO work_maintenance(owner_id,revision,draining,principal,request_key) VALUES(?1,?2,?3,?4,?5)",
            params![o, revision + 1, cmd.draining, a.session_id, cmd.request_key],
        )?;
        park_unsent(&tx, &s.store)?;
        let current = status(&tx, o)?;
        tx.commit()?;
        Ok(current)
    })())
}
