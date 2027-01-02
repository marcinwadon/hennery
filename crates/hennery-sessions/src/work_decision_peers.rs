//! An operator can delegate ordinary Work questions to one explicitly chosen session.
use crate::{AppState, delegation::SessionToolContext, store::Store, work_decisions};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    handler::Handler,
    http::{StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use hennery_gateway::identity::SessionIdentity;
use hennery_kernel::{auth, json::ApiJson, operator::Authenticated, secret::unix_now};
use rusqlite::{OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const MIGRATIONS: &[&str] = &[include_str!("work_decision_peers.sql")];
const PAGE_SIZE: usize = 100;
const MAX_TTL: i64 = 86_400;

#[derive(Debug)]
struct Project {
    id: String,
    hat: String,
    key: String,
    binding: String,
}

fn project(tx: &Transaction<'_>, owner: &str, hat: &str, key: Option<&str>, id: Option<&str>) -> Result<Project> {
    tx.query_row(
        "SELECT id,hat_id,project,binding FROM work_project_ids p
         WHERE owner_id=?1 AND hat_id=?2 AND (?3 IS NULL OR project=?3) AND (?4 IS NULL OR id=?4)
         AND NOT EXISTS(SELECT 1 FROM purged_hats h WHERE h.owner_id=p.owner_id AND h.hat_id=p.hat_id)",
        params![owner, hat, key, id],
        |r| {
            Ok(Project {
                id: r.get(0)?,
                hat: r.get(1)?,
                key: r.get(2)?,
                binding: r.get(3)?,
            })
        },
    )
    .optional()?
    .context("not_found")
}

#[derive(Serialize)]
struct Subject {
    id: String,
    title: Option<String>,
    host_id: String,
    agent: String,
    cwd: String,
    lifecycle: String,
}

fn subjects(tx: &Transaction<'_>, owner: &str, hat: &str, id: Option<&str>) -> Result<(Vec<Subject>, bool)> {
    let mut statement = tx.prepare(
        "SELECT s.id,s.title,s.host_id,s.agent,s.cwd,s.lifecycle FROM sessions s
         JOIN hosts h ON h.owner_id=s.owner_id AND h.id=s.host_id
         JOIN work_config_session_grants g ON g.owner_id=s.owner_id AND g.session_id=s.id
         WHERE s.owner_id=?1 AND s.hat_id=?2 AND (?3 IS NULL OR s.id=?3)
         AND s.lifecycle IN ('starting','active','parked') AND s.close_requested=0
         AND h.revoked_at IS NULL AND s.delegated_child=0
         AND NOT EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=s.owner_id AND a.session_id=s.id)
         ORDER BY s.last_event_at DESC,s.id LIMIT ?4",
    )?;
    let mut rows = statement
        .query_map(params![owner, hat, id, PAGE_SIZE as i64 + 1], |r| {
            Ok(Subject {
                id: r.get(0)?,
                title: r.get(1)?,
                host_id: r.get(2)?,
                agent: r.get(3)?,
                cwd: r.get(4)?,
                lifecycle: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let truncated = rows.len() > PAGE_SIZE;
    rows.truncate(PAGE_SIZE);
    let mut eligible = Vec::new();
    for row in rows {
        if hennery_kernel::hats::is_canonical(&row.cwd)
            && crate::delegation_runtime::same_hat_in(tx, owner, &row.host_id, hat, &row.cwd)?
        {
            eligible.push(row);
        }
    }
    Ok((eligible, truncated))
}

struct Receipt {
    id: String,
    session_id: String,
    project_binding: String,
    host_id: String,
    cwd: String,
    agent: String,
    action: String,
    created_at: i64,
    expires_at: i64,
}

impl Receipt {
    fn row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            session_id: r.get(1)?,
            project_binding: r.get(2)?,
            host_id: r.get(3)?,
            cwd: r.get(4)?,
            agent: r.get(5)?,
            action: r.get(6)?,
            created_at: r.get(7)?,
            expires_at: r.get(8)?,
        })
    }

    fn active(&self, project: &Project, now: i64) -> bool {
        self.action == "grant" && self.project_binding == project.binding && self.expires_at > now
    }

    fn matches_subject(&self, host: &str, cwd: &str, agent: &str) -> bool {
        self.host_id == host && self.cwd == cwd && self.agent == agent
    }
}

fn receipt(tx: &Transaction<'_>, owner: &str, project: &Project, session: &str) -> Result<Option<Receipt>> {
    Ok(tx
        .query_row(
            "SELECT id,session_id,project_binding,host_id,cwd,agent,action,created_at,expires_at
         FROM work_decision_peer_consents WHERE owner_id=?1 AND project_id=?2 AND session_id=?3
         ORDER BY sequence DESC LIMIT 1",
            params![owner, project.id, session],
            Receipt::row,
        )
        .optional()?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    project: String,
    session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Grant,
    Revoke,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    project_id: String,
    binding: String,
    session_id: String,
    expected_consent_id: Option<String>,
    action: Action,
    ttl_seconds: Option<i64>,
}

fn bounded(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max && !text.contains('\0')
}

fn snapshot(tx: &Transaction<'_>, owner: &str, project: &Project, session: Option<&str>, now: i64) -> Result<Value> {
    let (sessions, sessions_truncated) = subjects(tx, owner, &project.hat, session)?;
    let mut query = tx.prepare(
        "SELECT c.id,c.session_id,c.project_binding,c.host_id,c.cwd,c.agent,c.action,c.created_at,c.expires_at
         FROM work_decision_peer_consents c WHERE c.owner_id=?1 AND c.project_id=?2
         AND (?3 IS NULL OR c.session_id=?3)
         AND NOT EXISTS(SELECT 1 FROM work_decision_peer_consents later WHERE later.owner_id=c.owner_id
             AND later.project_id=c.project_id AND later.session_id=c.session_id AND later.sequence>c.sequence)
         ORDER BY c.sequence DESC LIMIT ?4",
    )?;
    let rows = query
        .query_map(params![owner, project.id, session, PAGE_SIZE as i64 + 1], Receipt::row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let grants_truncated = rows.len() > PAGE_SIZE;
    let mut grants = Vec::new();
    for item in rows.into_iter().take(PAGE_SIZE) {
        let status = if item.action == "revoke" {
            "revoked"
        } else if item.expires_at <= now {
            "expired"
        } else if item.project_binding != project.binding {
            "stale"
        } else if sessions.iter().any(|subject| {
            subject.id == item.session_id && item.matches_subject(&subject.host_id, &subject.cwd, &subject.agent)
        }) {
            "active"
        } else {
            let (exact, _) = subjects(tx, owner, &project.hat, Some(&item.session_id))?;
            if exact
                .iter()
                .any(|subject| item.matches_subject(&subject.host_id, &subject.cwd, &subject.agent))
            {
                "active"
            } else {
                "stale"
            }
        };
        grants.push(
            json!({"id":item.id,"session_id":item.session_id,"expires_at":item.expires_at,
            "created_at":item.created_at,"status":status}),
        );
    }
    Ok(
        json!({"project_id":project.id,"binding":project.binding,"sessions":sessions,"grants":grants,
        "sessions_truncated":sessions_truncated,"grants_truncated":grants_truncated}),
    )
}

fn change_in(tx: &Transaction<'_>, owner: &str, project: &Project, input: Change, now: i64) -> Result<()> {
    ensure!(
        input.project_id == project.id && input.binding == project.binding,
        "stale_consent"
    );
    ensure!(bounded(&input.session_id, 128), "invalid_arguments");
    let previous = receipt(tx, owner, project, &input.session_id)?;
    ensure!(
        previous.as_ref().map(|r| r.id.as_str()) == input.expected_consent_id.as_deref(),
        "stale_consent"
    );
    let (host, cwd, agent, action, expires) = match input.action {
        Action::Grant => {
            let ttl = input
                .ttl_seconds
                .filter(|ttl| (60..=MAX_TTL).contains(ttl))
                .context("invalid_arguments")?;
            let (subjects, _) = subjects(tx, owner, &project.hat, Some(&input.session_id))?;
            let subject = subjects.into_iter().next().context("not_found")?;
            (subject.host_id, subject.cwd, subject.agent, "grant", now + ttl)
        }
        Action::Revoke => {
            ensure!(input.ttl_seconds.is_none(), "invalid_arguments");
            let previous = previous.filter(|r| r.action == "grant").context("stale_consent")?;
            (previous.host_id, previous.cwd, previous.agent, "revoke", now)
        }
    };
    tx.execute(
        "INSERT INTO work_decision_peer_consents(owner_id,id,project_id,project_binding,session_id,host_id,cwd,agent,action,created_at,expires_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![owner, uuid::Uuid::now_v7().to_string(), project.id, project.binding, input.session_id,
            host, cwd, agent, action, now, expires],
    )?;
    Ok(())
}

fn manage(state: &AppState, hat: &str, filter: Filter, change: Option<(Authenticated, Change)>) -> Response {
    let result = (|| -> Result<Value> {
        ensure!(
            bounded(&filter.project, 1024) && filter.session_id.as_ref().is_none_or(|id| bounded(id, 128)),
            "invalid_arguments"
        );
        let mut conn = state.store.conn();
        let tx = conn.transaction_with_behavior(if change.is_some() {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let owner = state.store.owner_id();
        let now = unix_now();
        if let Some((actor, input)) = change {
            crate::work_runner::require_fresh(&tx, owner, &actor)?;
            let project = project(&tx, owner, hat, Some(&filter.project), Some(&input.project_id))?;
            change_in(&tx, owner, &project, input, now)?;
        }
        let project = project(&tx, owner, hat, Some(&filter.project), None)?;
        let response = snapshot(&tx, owner, &project, filter.session_id.as_deref(), now)?;
        tx.commit()?;
        Ok(response)
    })();
    match result {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(e) => match e.to_string().as_str() {
            "step_up" => auth::step_up_required(),
            "invalid_arguments" => {
                crate::api::error(StatusCode::BAD_REQUEST, "invalid_arguments", "Invalid Work consent")
            }
            "not_found" => crate::api::error(
                StatusCode::NOT_FOUND,
                "not_found",
                "No such project or eligible peer session",
            ),
            "stale_consent" => {
                crate::api::error(StatusCode::CONFLICT, "stale_consent", "Reload the Work peer consents")
            }
            _ => crate::api::internal(e),
        },
    }
}

async fn read(State(state): State<AppState>, Path(hat): Path<String>, Query(filter): Query<Filter>) -> Response {
    manage(&state, &hat, filter, None)
}

async fn write(
    State(state): State<AppState>,
    Path(hat): Path<String>,
    Query(filter): Query<Filter>,
    Extension(actor): Extension<Authenticated>,
    ApiJson(input): ApiJson<Change>,
) -> Response {
    manage(&state, &hat, filter, Some((actor, input)))
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/hats/{hat}/work/decision-peers",
        get(read).post(write.layer(middleware::from_fn(auth::require_step_up))),
    )
}

pub(crate) fn handles(name: &str) -> bool {
    matches!(name, "work_decision_projects" | "work_get_question" | "work_answer")
}

pub(crate) fn discovery() -> Vec<Value> {
    let string = json!({"type":"string","minLength":1,"maxLength":160});
    let read = json!({"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false});
    vec![
        json!({"name":"work_decision_projects","description":"List the project-scoped ordinary Work question consents assigned to this session.","annotations":read,"inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"work_get_question","description":"Read the current ordinary Work question for a ticket in an explicitly granted project. Use the project_id and ticket_id. The result includes the consent_id and question fences needed to answer.","annotations":read,"inputSchema":{"type":"object","properties":{"project_id":string,"ticket_id":string},"required":["project_id","ticket_id"],"additionalProperties":false}}),
        json!({"name":"work_answer","description":"Answer exactly the ordinary Work question returned by work_get_question during a native operator turn. Use the live consent_id, question version, attempt generation and decision_id. Preserve the request_key and payload across retries. Permission prompts, external effect verification and manual GO require the operator.","annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","properties":{"project_id":string,"consent_id":string,"ticket_id":string,"decision_id":{"type":"string","pattern":"^[a-f0-9]{32}$"},"expected_version":{"type":"integer","minimum":1},"generation":{"type":"integer","minimum":1},"request_key":{"type":"string","minLength":1,"maxLength":128},"answer":{"type":"string","minLength":1,"maxLength":6000}},"required":["project_id","consent_id","ticket_id","decision_id","expected_version","generation","request_key","answer"],"additionalProperties":false}}),
    ]
}

fn active_projects_in(tx: &Transaction<'_>, owner: &str, c: &SessionToolContext, now: i64) -> Result<Value> {
    let mut statement = tx.prepare(
        "SELECT p.id,p.project,m.id,m.expires_at FROM work_decision_peer_consents m JOIN work_project_ids p
            ON p.owner_id=m.owner_id AND p.id=m.project_id
         WHERE m.owner_id=?1 AND m.session_id=?2 AND p.hat_id=?3 AND m.project_binding=p.binding
         AND m.host_id=?4 AND m.cwd=?5 AND m.agent=?6 AND m.action='grant' AND m.expires_at>?7
         AND NOT EXISTS(SELECT 1 FROM work_decision_peer_consents later WHERE later.owner_id=m.owner_id
             AND later.project_id=m.project_id AND later.session_id=m.session_id AND later.sequence>m.sequence)
         ORDER BY m.sequence DESC LIMIT ?8",
    )?;
    let mut projects = statement
        .query_map(
            params![
                owner,
                c.session_id(),
                c.hat_id(),
                c.host_id(),
                c.canonical_cwd(),
                c.agent(),
                now,
                PAGE_SIZE as i64 + 1
            ],
            |r| {
                Ok(
                    json!({"project_id":r.get::<_,String>(0)?,"project":r.get::<_,String>(1)?,
                "consent_id":r.get::<_,String>(2)?,"expires_at":r.get::<_,i64>(3)?}),
                )
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let truncated = projects.len() > PAGE_SIZE;
    projects.truncate(PAGE_SIZE);
    Ok(json!({"projects":projects,"truncated":truncated}))
}

pub(crate) fn available(store: &Store, identity: &SessionIdentity) -> Result<bool> {
    let mut conn = store.conn();
    let tx = conn.transaction()?;
    let c = crate::work_runner::config::access(&tx, store, identity, false)?;
    let projects = active_projects_in(&tx, store.owner_id(), &c, unix_now())?;
    Ok(projects["projects"].as_array().is_some_and(|p| !p.is_empty()))
}

pub(crate) fn trusted_native_turn(tx: &Transaction<'_>, owner: &str, session: &str) -> Result<bool> {
    // A client or another session can steer an open turn. The durable steering
    // event precedes host delivery and survives dismissal of the operation.
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN turns t
           ON t.owner_id=s.owner_id AND t.session_id=s.id AND t.turn_id=s.open_turn_id
         WHERE s.owner_id=?1 AND s.id=?2 AND json_extract(t.input_origin,'$.kind')='operator'
         AND NOT EXISTS(SELECT 1 FROM events e WHERE e.owner_id=s.owner_id AND e.session_id=s.id
             AND e.kind='steering_attempt' AND json_extract(e.body,'$.turn_id')=t.turn_id
             AND coalesce(json_extract(e.body,'$.origin.kind'),'unknown')<>'operator')
         AND NOT EXISTS(SELECT 1 FROM external_operations e WHERE e.owner_id=s.owner_id AND e.session_id=s.id
             AND e.tool='session_prompt' AND e.steering_turn=t.turn_id)
         AND NOT EXISTS(SELECT 1 FROM answer_queue a JOIN pending p ON p.owner_id=a.owner_id AND p.pending_id=a.pending_id
             WHERE a.owner_id=s.owner_id AND a.session_id=s.id AND p.turn_id=t.turn_id
             AND json_extract(a.input_origin,'$.kind')='external_client'))",
        params![owner, session],
        |r| r.get(0),
    )?)
}

fn require_native_turn(tx: &Transaction<'_>, owner: &str, session: &str) -> Result<()> {
    ensure!(trusted_native_turn(tx, owner, session)?, "operator_required");
    Ok(())
}

fn scoped_project(
    tx: &Transaction<'_>,
    store: &Store,
    c: &SessionToolContext,
    id: &str,
    consent: Option<&str>,
) -> Result<(Project, Receipt)> {
    ensure!(bounded(id, 160), "invalid_arguments");
    let project = project(tx, store.owner_id(), c.hat_id(), None, Some(id))?;
    let current = receipt(tx, store.owner_id(), &project, c.session_id())?
        .filter(|r| r.active(&project, unix_now()) && r.matches_subject(c.host_id(), c.canonical_cwd(), c.agent()))
        .context("not_found")?;
    ensure!(consent.is_none_or(|id| id == current.id), "not_found");
    Ok((project, current))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadQuestion {
    project_id: String,
    ticket_id: String,
}

pub(crate) fn execute(store: &Store, identity: &SessionIdentity, name: &str, mut args: Value) -> Result<Value> {
    ensure!(args.to_string().len() <= 64 * 1024, "invalid_arguments");
    let mut conn = store.conn();
    let tx = conn.transaction_with_behavior(if name == "work_answer" {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let c = crate::work_runner::config::access(&tx, store, identity, true)?;
    let owner = store.owner_id();
    let out = match name {
        "work_decision_projects" => {
            ensure!(args == json!({}), "invalid_arguments");
            require_native_turn(&tx, owner, c.session_id())?;
            active_projects_in(&tx, owner, &c, unix_now())?
        }
        "work_get_question" => {
            let input: ReadQuestion = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
            ensure!(bounded(&input.ticket_id, 128), "invalid_arguments");
            let (project, receipt) = scoped_project(&tx, store, &c, &input.project_id, None)?;
            require_native_turn(&tx, owner, c.session_id())?;
            let question = work_decisions::current_in(&tx, store, &project.hat, &project.key, &input.ticket_id)?;
            json!({"project_id":project.id,"consent_id":receipt.id,"question":question})
        }
        "work_answer" => {
            let fields = args.as_object_mut().context("invalid_arguments")?;
            let id = fields.remove("project_id").context("invalid_arguments")?;
            let consent = fields.remove("consent_id").context("invalid_arguments")?;
            let (project, receipt) = scoped_project(
                &tx,
                store,
                &c,
                id.as_str().context("invalid_arguments")?,
                Some(consent.as_str().context("invalid_arguments")?),
            )?;
            require_native_turn(&tx, owner, c.session_id())?;
            let input = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
            work_decisions::answer_in(
                &tx,
                store,
                &project.hat,
                &project.key,
                input,
                &format!("session:{}", c.session_id()),
                &receipt.id,
            )?
        }
        _ => anyhow::bail!("invalid_arguments"),
    };
    tx.commit()?;
    Ok(out)
}
