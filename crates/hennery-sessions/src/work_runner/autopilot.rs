//! One operator review selects the entire displayed software-only closure.
//! It grants no power to a session or connected client to arm another plan.
mod admission;
use super::{api, project_tools::digest, runner_in};
use crate::{AppState, store::Store, tickets::Ticket};
pub(super) use admission::{admit, candidates, current, maintain, manual, stage};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Router,
    extract::{Path, Query, State},
    handler::Handler,
    middleware,
    response::Response,
    routing::get,
};
use hennery_kernel::{
    auth,
    json::ApiJson,
    operator::Authenticated,
    secret::{random_bytes, unix_now},
};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

pub(super) fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/hats/{hat}/work/autopilot",
        get(read).post(write.layer(middleware::from_fn(auth::require_step_up))),
    )
}

#[derive(Deserialize)]
struct Project {
    project: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Command {
    project: String,
    request_key: String,
    action: Action,
}
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Start {
        nonce: String,
        review_expires: i64,
        budget: i64,
        delay_minutes: i64,
        duration_minutes: i64,
    },
    Stop {
        run_id: String,
    },
}

#[derive(Serialize)]
struct Member {
    key: String,
    id: String,
    version: i64,
    title: String,
    description: String,
    criteria: Vec<String>,
    resources: Vec<String>,
    requires: Vec<String>,
}

struct Review {
    pid: String,
    revision: i64,
    policy: String,
    scope: Vec<Member>,
    view: Value,
}
static KEY: LazyLock<[u8; 32]> = LazyLock::new(random_bytes);
impl Review {
    fn sign(&self, a: &Authenticated, expires: i64) -> Result<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&*KEY)?;
        mac.update(&serde_json::to_vec(&(
            &a.owner_id,
            &a.session_id,
            &self.pid,
            &self.policy,
            &self.view,
            expires,
        ))?);
        Ok(mac)
    }
}

// Only fresh additions with affirmative resource labels. Closing GO later
// cannot enlarge this set. No source, historical pause or outside edge.
fn eligible(tx: &Transaction<'_>, o: &str, h: &str, p: &str, receipt: &Value) -> Result<Vec<Member>> {
    let Some(keys) = receipt["additions"].as_array() else {
        return Ok(vec![]);
    };
    let mut names = BTreeMap::new();
    for key in keys {
        let key = key.as_str().context("conflict")?;
        names.insert(
            receipt["ticket_ids"][key].as_str().context("conflict")?.to_owned(),
            key.to_owned(),
        );
    }
    let mut q = tx.prepare(
        "SELECT t.body FROM work_tickets t WHERE t.owner_id=?1 AND t.hat_id=?2 AND t.project=?3
        AND t.id IN(SELECT value FROM json_each(?4)) AND t.status='paused' AND t.version=1
        AND NOT EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=?1 AND a.ticket_id=t.id)
        AND NOT EXISTS(SELECT 1 FROM native_work_links l WHERE l.owner_id=?1 AND l.hat_id=?2 AND l.ticket_id=t.id)
        AND NOT EXISTS(SELECT 1 FROM work_tickets child WHERE child.owner_id=?1 AND child.parent_id=t.id)
        AND NOT EXISTS(SELECT 1 FROM work_pilot_members m WHERE m.owner_id=?1 AND m.ticket_id=t.id)
        ORDER BY t.id",
    )?;
    let ids = serde_json::to_string(&names.keys().collect::<Vec<_>>())?;
    let mut items = Vec::new();
    for raw in q.query_map(params![o, h, p, ids], |r| r.get::<_, String>(0))? {
        let t: Ticket = serde_json::from_str(&raw?)?;
        if !t.manual_gate
            && !t.archived
            && t.parent_id.is_none()
            && t.source.is_none()
            && !t.require_operator_access
            && t.authority.is_empty()
            && !t.criteria.is_empty()
            && !t.plan_resources.is_empty()
            && t.plan_resources
                .iter()
                .all(|x| matches!(x.as_str(), "simulator" | "offline" | "checkout"))
        {
            items.push(t);
        }
    }
    let mut accepted = BTreeSet::new();
    let mut scope = vec![];
    loop {
        let mut next = vec![];
        let before = scope.len();
        for t in items {
            if t.dependencies.iter().all(|id| accepted.contains(id)) {
                accepted.insert(t.id.clone());
                scope.push(Member {
                    key: names[&t.id].clone(),
                    id: t.id,
                    title: t.title,
                    description: t.description,
                    version: t.version,
                    resources: t.plan_resources,
                    criteria: t.criteria.into_iter().map(|c| c.text).collect(),
                    requires: t.dependencies.iter().map(|id| names[id].clone()).collect(),
                });
            } else {
                next.push(t)
            }
        }
        if scope.len() == before {
            break;
        }
        items = next;
    }
    Ok(scope)
}

fn review(tx: &Transaction<'_>, o: &str, h: &str, p: &str) -> Result<Review> {
    let pid: String = tx
        .query_row(
            "SELECT id FROM work_project_ids WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND
        NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2)",
            params![o, h, p],
            |r| r.get(0),
        )
        .optional()?
        .context("not_found")?;
    let (revision,raw)=tx.query_row("SELECT revision,receipt FROM work_plan_reviews WHERE owner_id=?1 AND project_id=?2 AND receipt IS NOT NULL ORDER BY revision DESC LIMIT 1",
        params![o,pid],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?.unwrap_or((0,"{}".into()));
    let mut view = json!({"hat_id":h,"project":p,"revision":revision,"reason":"plan.required","members":[]});
    let (epoch, draining) = super::maintenance::state(tx, o)?;
    view["maintenance_revision"] = json!(epoch);
    let policy: String = tx
        .query_row(
            "SELECT policy FROM work_pilot_policy WHERE owner_id=?1 AND project_id=?2 AND enabled=1",
            params![o, pid],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let mut scope = vec![];
    let run=tx.query_row("SELECT id,revision,starts,expires,budget,stopped,
         (SELECT count(*) FROM work_pilot_slots s WHERE s.owner_id=?1 AND s.run_id=r.id),
         (SELECT count(*) FROM work_pilot_members m JOIN work_tickets t ON t.owner_id=?1 AND t.id=m.ticket_id WHERE m.owner_id=?1 AND m.run_id=r.id AND t.status='blocked'),
         (SELECT count(*) FROM work_pilot_slots s JOIN work_attempts a ON a.owner_id=?1 AND a.ticket_id=s.ticket_id AND a.generation=s.generation WHERE s.owner_id=?1 AND s.run_id=r.id AND a.phase IN ('starting','running','stopping')),
         EXISTS(SELECT 1 FROM work_pilot_valid v WHERE v.owner_id=?1 AND v.id=r.id)
        FROM work_pilot_runs r WHERE r.owner_id=?1 AND project_id=?2 ORDER BY revision DESC LIMIT 1",
        params![o,pid],|r|Ok(json!({"id":r.get::<_,String>(0)?,"revision":r.get::<_,i64>(1)?,"starts":r.get::<_,i64>(2)?,"expires":r.get::<_,i64>(3)?,
           "budget":r.get::<_,i64>(4)?,"stopped":r.get::<_,Option<String>>(5)?,"used":r.get::<_,i64>(6)?,"blocked":r.get::<_,i64>(7)?,"occupied":r.get::<_,i64>(8)?,"valid":r.get::<_,bool>(9)?}))).optional()?;
    let runner = runner_in(tx, o, h, p)?;
    if let Some(r) = &runner {
        view["runner"] =
            json!({"host":r.host_id,"cwd":r.cwd,"agent":r.agent,"config":r.session_config,"revision":r.revision});
    }
    if let Some(run) = run.filter(|v| v["stopped"].is_null() || v["revision"] == revision || v["occupied"] != 0) {
        let reason = if !run["stopped"].is_null() {
            "plan.stopped"
        } else if run["valid"] != true {
            "plan.stopping"
        } else if run["starts"].as_i64().unwrap_or_default() > unix_now() {
            "plan.scheduled"
        } else if run["blocked"] != 0 {
            "plan.decision"
        } else if run["used"] == run["budget"] {
            "plan.budget"
        } else if run["occupied"] != 0 {
            "plan.running"
        } else if let Some(r) = &runner {
            let simulator:bool=tx.query_row("SELECT coalesce(min(m.simulator),0) FROM work_pilot_members m
                JOIN work_tickets t ON t.owner_id=m.owner_id AND t.id=m.ticket_id
                WHERE m.owner_id=?1 AND m.run_id=?2 AND t.status IN ('paused','queued')
                AND NOT EXISTS(SELECT 1 FROM work_ticket_dependencies d JOIN work_tickets p ON p.owner_id=d.owner_id AND p.id=d.dependency_id
                  WHERE d.owner_id=m.owner_id AND d.ticket_id=m.ticket_id AND p.status<>'done')",
                params![o,run["id"].as_str()],|r|r.get(0))?;
            admission::capacity(tx, o, r, true, simulator)?.unwrap_or("plan.waiting")
        } else {
            "plan.stopping"
        };
        view["run"] = run;
        view["reason"] = json!(reason);
        let mut q=tx.prepare("SELECT m.external_key,t.status FROM work_pilot_members m LEFT JOIN work_tickets t ON t.owner_id=m.owner_id AND t.id=m.ticket_id
            WHERE m.owner_id=?1 AND m.run_id=?2 ORDER BY m.external_key")?;
        view["progress"] = Value::Array(
            q.query_map(params![o, view["run"]["id"].as_str()], |r| {
                Ok(json!({"key":r.get::<_,String>(0)?,"status":r.get::<_,Option<String>>(1)?}))
            })?
            .collect::<rusqlite::Result<_>>()?,
        );
    } else if draining {
        view["reason"] = json!("work_draining");
    } else if revision > 0 {
        if let Some(r) = runner
            && !policy.is_empty()
            && crate::delegation_runtime::same_hat_in(tx, o, &r.host_id, h, &r.cwd)?
        {
            let receipt: Value = serde_json::from_str(&raw)?;
            scope = eligible(tx, o, h, p, &receipt)?;
            view["members"] = json!(scope);
            view["excluded"] = json!(receipt["ticket_ids"].as_object().map_or(0, |m| m.len()) - scope.len());
            view["reason"] = json!(if scope.is_empty() { "plan.empty" } else { "plan.review" });
        } else {
            view["reason"] = json!("runner.disabled");
        }
    }
    Ok(Review {
        pid,
        revision,
        policy,
        scope,
        view,
    })
}

async fn read(
    State(s): State<AppState>,
    Path(h): Path<String>,
    Query(q): Query<Project>,
    Extension(a): Extension<Authenticated>,
) -> Response {
    let mut resp = api::respond((|| {
        let mut conn = s.store.conn();
        let tx = conn.transaction()?;
        let mut r = review(&tx, s.store.owner_id(), &h, &q.project)?;
        if !r.scope.is_empty() {
            let expires = unix_now() + 300;
            let nonce = hex::encode(r.sign(&a, expires)?.finalize().into_bytes());
            r.view["review_expires"] = json!(expires);
            r.view["nonce"] = json!(nonce);
        }
        if let Some(host) = r.view["runner"]["host"].as_str() {
            r.view["online"] = json!(s.hub.is_ready(host));
        }
        Ok(r.view)
    })());
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    resp
}

async fn write(
    State(s): State<AppState>,
    Path(h): Path<String>,
    Extension(a): Extension<Authenticated>,
    ApiJson(cmd): ApiJson<Command>,
) -> Response {
    api::respond(execute(&s.store, &h, &a, cmd))
}

fn execute(store: &Store, h: &str, a: &Authenticated, cmd: Command) -> Result<Value> {
    let mut c = store.conn();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let o = store.owner_id();
    api::require_fresh(&tx, o, a)?;
    ensure!(super::project_tools::bounded(&cmd.request_key, 160), "invalid");
    let hash = digest(&(h, &a.session_id, &cmd))?;
    let key = cmd.request_key;
    let p = cmd.project;
    let id = match cmd.action {
        Action::Start {
            nonce,
            review_expires,
            budget,
            delay_minutes,
            duration_minutes,
        } => {
            if let Some((id, d)) = tx
                .query_row(
                    "SELECT id,digest FROM work_pilot_runs WHERE owner_id=?1 AND request_key=?2",
                    params![o, key],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            {
                ensure!(hash == d, "conflict");
                return Ok(json!({"run_id":id}));
            }
            ensure!(
                (1..=64).contains(&budget)
                    && (0..=60).contains(&delay_minutes)
                    && (1..=240).contains(&duration_minutes),
                "invalid"
            );
            ensure!(!super::maintenance::draining(&tx, o)?, "work_draining");
            let r = review(&tx, o, h, &p)?;
            ensure!(
                !r.scope.is_empty()
                    && review_expires > unix_now()
                    && nonce.len() == 64
                    && r.sign(a, review_expires)?
                        .verify_slice(&hex::decode(nonce).ok().context("conflict")?)
                        .is_ok(),
                "conflict"
            );
            let id = uuid::Uuid::now_v7().to_string();
            let starts = unix_now() + delay_minutes * 60;
            tx.execute("INSERT INTO work_pilot_runs(owner_id,hat_id,project_id,project,id,revision,policy,principal,request_key,digest,starts,expires,budget)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",params![o,h,r.pid,p,id,r.revision,r.policy,a.session_id,key,hash,starts,starts+duration_minutes*60,budget])?;
            for m in r.scope {
                tx.execute("INSERT INTO work_pilot_members(owner_id,run_id,ticket_id,external_key,version,simulator) VALUES(?1,?2,?3,?4,?5,?6)",
                    params![o,id,m.id,m.key,m.version,m.resources.iter().any(|x|x=="simulator")])?;
            }
            id
        }
        Action::Stop { run_id } => {
            ensure!(
                tx.execute(
                    "UPDATE work_pilot_runs SET stopped_by=CASE WHEN stopped IS NULL THEN ?5 ELSE stopped_by END,stopped=coalesce(stopped,'operator'),ended=coalesce(ended,unixepoch())
                 WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND id=?4",
                    params![o, h, p, run_id, a.session_id]
                )? == 1,
                "conflict"
            );
            admission::hold(store, &tx, Some(&run_id))?;
            run_id
        }
    };
    tx.commit()?;
    Ok(json!({"run_id":id}))
}
