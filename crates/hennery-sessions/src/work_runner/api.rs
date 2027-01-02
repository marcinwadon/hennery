use super::{Runner, manual_run, runner_in};
use crate::{
    AppState,
    api::{error, internal},
    tickets::{Ticket, UpdateTicket},
};
use anyhow::{Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    handler::Handler,
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hennery_kernel::{
    auth,
    json::ApiJson,
    operator::{Authenticated, STEP_UP_SECS},
    secret::unix_now,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn router(state: AppState) -> Router {
    let routes = Router::new()
        .route("/api/hats/{hat}/work/projects", get(read_projects))
        .route(
            "/api/hats/{hat}/work/runner",
            get(read_runner).put(write_runner.layer(middleware::from_fn(auth::require_step_up))),
        )
        .route("/api/hats/{hat}/work/tickets/{id}/execution", get(read_execution))
        .route("/api/hats/{hat}/work/tickets/{id}/run", post(run_manually))
        .route("/api/hats/{hat}/work/tickets/{id}", axum::routing::delete(delete))
        .route("/api/hats/{hat}/work/tickets/{id}/answer", post(answer))
        .route("/api/hats/{hat}/work/tickets/{id}/instruction", post(instruct))
        .route(
            "/api/hats/{hat}/work/tickets/{id}/confirm-stop",
            post(confirm_stop.layer(middleware::from_fn(auth::require_step_up))),
        )
        .route("/api/hats/{hat}/work/tickets/{id}/go", post(approve_gate))
        .merge(super::config::routes())
        .route("/api/hats/{hat}/work/origins", post(crate::work_rules::linked::submit))
        .route(
            "/api/hats/{hat}/work/tickets/{id}/proof",
            post(crate::work_rules::linked::proof::submit),
        )
        .route(
            "/api/hats/{hat}/work/tickets/{id}/proof/{sequence}/revoke",
            post(crate::work_rules::linked::proof::revoke),
        )
        .merge(super::daily::routes())
        .merge(super::decisions::routes())
        .merge(crate::work_decision_peers::routes())
        .merge(super::maintenance::routes())
        .merge(super::autopilot::routes())
        .layer(DefaultBodyLimit::max(32 * 1024))
        .merge(super::plans::routes());
    auth::operator_only(routes, state.operator.clone()).with_state(state)
}

pub(crate) fn respond<T: serde::Serialize>(result: Result<T>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => match e.to_string().as_str() {
            "not_found" | "ticket_not_found" => error(StatusCode::NOT_FOUND, "not_found", "No such ticket or project"),
            "work_draining" => error(
                StatusCode::CONFLICT,
                "work_draining",
                "Work admission paused for maintenance.",
            ),
            "work_pilot_reserved" => error(
                StatusCode::CONFLICT,
                "work_pilot_reserved",
                "Stop the plan before starting this ticket manually. Only an operator may start a former plan ticket.",
            ),
            "plan_large" => error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "plan_large",
                "This project exceeds the plan review limits.",
            ),
            "plan_duplicate" => error(
                StatusCode::BAD_REQUEST,
                "plan_duplicate",
                "A dependency is listed more than once.",
            ),
            "plan_reference" => error(
                StatusCode::BAD_REQUEST,
                "plan_reference",
                "Check all references within this project.",
            ),
            "origin_unavailable" => error(
                StatusCode::BAD_GATEWAY,
                "origin_unavailable",
                "Exact GitHub read incomplete. Check the URL and host access.",
            ),
            "step_up" => auth::step_up_required(),
            "invalid" | "invalid_rule" | "invalid_url" | "invalid_ticket" => {
                error(StatusCode::BAD_REQUEST, "invalid", "Invalid work request")
            }
            "version_conflict"
            | "source_conflict"
            | "observer_host_unavailable"
            | "tracked_repository"
            | "ticket_conflict"
            | "ticket_request_conflict"
            | "work_runner_revision"
            | "conflict" => error(StatusCode::CONFLICT, "work_conflict", "Work changed; reload and review"),
            "ticket_closed" => error(
                StatusCode::CONFLICT,
                "ticket_closed",
                "Reopen the ticket before giving it instructions",
            ),
            "effect_uncertain" => error(
                StatusCode::CONFLICT,
                "effect_uncertain",
                "The instruction was not saved: verify the previous external action before starting a round",
            ),
            "work_runner_config_binding" => error(
                StatusCode::CONFLICT,
                "work_runner_config_binding",
                "Review or clear the runtime settings when changing the runner host, folder or agent",
            ),
            "work_gate_state" => error(
                StatusCode::CONFLICT,
                "work_gate_state",
                "Only a paused manual gate can be approved",
            ),
            "ticket_dependency_incomplete" => error(
                StatusCode::CONFLICT,
                "ticket_dependency_incomplete",
                "Complete the required tickets before approving GO",
            ),
            "ticket_active" => error(
                StatusCode::CONFLICT,
                "ticket_active",
                "A session is still working on this ticket. Pause it and wait for the session to stop",
            ),
            "ticket_has_children" => error(
                StatusCode::CONFLICT,
                "ticket_has_children",
                "Move or delete its child tickets first",
            ),
            "ticket_has_dependents" => error(
                StatusCode::CONFLICT,
                "ticket_has_dependents",
                "Other tickets depend on this ticket. Remove those dependencies first",
            ),
            "runner_overlap" => error(
                StatusCode::CONFLICT,
                "runner_overlap",
                "This host, agent and directory already run a different project",
            ),
            "source_hat" => error(
                StatusCode::CONFLICT,
                "hat_mismatch",
                "Runner directory does not belong to this hat",
            ),
            code if manual_run::explanation(code).is_some() => {
                let message = manual_run::explanation(code).expect("known manual run refusal");
                error(StatusCode::CONFLICT, code, message)
            }
            _ => internal(e),
        },
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManualRun {
    expected_version: i64,
    runner_revision: i64,
    request_key: String,
}

async fn run_manually(
    State(state): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    ApiJson(input): ApiJson<ManualRun>,
) -> Response {
    respond((|| {
        let mut c = state.store.conn();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let ticket = manual_run::request_in(
            &tx,
            &state.store,
            &hat,
            None,
            &id,
            input.expected_version,
            input.runner_revision,
            &input.request_key,
            "operator:manual-run",
        )?;
        tx.commit()?;
        Ok(ticket)
    })())
}

#[derive(Deserialize)]
struct Project {
    project: String,
}
async fn read_projects(State(state): State<AppState>, Path(hat): Path<String>) -> Response {
    respond((|| {
        let mut c = state.store.conn();
        let tx = c.transaction()?;
        Ok(json!({"projects": super::projects_in(&tx, state.store.owner_id(), &hat)?}))
    })())
}
async fn read_runner(State(state): State<AppState>, Path(hat): Path<String>, Query(q): Query<Project>) -> Response {
    respond((|| {
        let mut c = state.store.conn();
        let tx = c.transaction()?;
        runner_in(&tx, state.store.owner_id(), &hat, &q.project)
    })())
}
async fn write_runner(
    State(state): State<AppState>,
    Path(hat): Path<String>,
    Query(q): Query<Project>,
    Extension(authenticated): Extension<Authenticated>,
    ApiJson(r): ApiJson<Runner>,
) -> Response {
    respond((|| {
        let mut c = state.store.conn();
        let tx = c.transaction()?;
        require_fresh(&tx, state.store.owner_id(), &authenticated)?;
        let saved = save_runner_in(&tx, state.store.owner_id(), &hat, &q.project, r)?;
        tx.commit()?;
        Ok(saved)
    })())
}

pub(crate) fn require_fresh(tx: &rusqlite::Transaction<'_>, o: &str, authenticated: &Authenticated) -> Result<()> {
    let now = unix_now();
    ensure!(authenticated.owner_id==o && tx.query_row("SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE owner_id=?1 AND id_hash=?2 AND expires_at>?3 AND last_step_up_at>?4)",params![o,authenticated.session_id,now,now-STEP_UP_SECS],|r|r.get::<_,bool>(0))?,"step_up");
    Ok(())
}

pub(super) fn save_runner_in(
    tx: &rusqlite::Transaction<'_>,
    o: &str,
    hat: &str,
    project: &str,
    mut r: Runner,
) -> Result<Runner> {
    ensure!(
        !project.trim().is_empty()
            && project.len() <= 1024
            && !r.agent.trim().is_empty()
            && r.agent.len() <= 128
            && !r.host_id.is_empty()
            && r.host_id.len() <= 128
            && hennery_kernel::hats::is_canonical(&r.cwd)
            && r.cwd.len() <= 4096
            && (1..=8).contains(&r.concurrency),
        "invalid"
    );
    ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM hats h WHERE owner_id=?1 AND id=?2 AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=h.id))",params![o,hat],|r|r.get::<_,bool>(0))?,"not_found");
    let previous = runner_in(tx, o, hat, project)?;
    ensure!(previous.as_ref().map_or(0, |p| p.revision) == r.revision, "conflict");
    let binding_changed = previous
        .as_ref()
        .is_some_and(|p| p.host_id != r.host_id || p.agent != r.agent || p.cwd != r.cwd);
    if let Some(config) = &r.session_config {
        config.validate()?;
        if config == &super::runner_session::Overrides::default() {
            r.session_config = None;
        }
    } else if let Some(config) = previous.as_ref().and_then(|p| p.session_config.as_ref()) {
        ensure!(!binding_changed, "work_runner_config_binding");
        r.session_config = Some(config.clone());
    }
    if r.enabled || r.session_config.is_some() {
        ensure!(
            crate::delegation_runtime::same_hat_in(tx, o, &r.host_id, hat, &r.cwd)?,
            "source_hat"
        );
    }
    if r.enabled {
        ensure!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM work_runners WHERE owner_id=?1 AND hat_id=?2 AND project<>?3 AND host_id=?4 AND agent=?5 AND cwd=?6 AND enabled=1)",
                params![o,hat,project,r.host_id,r.agent,r.cwd],|r|r.get::<_,bool>(0))?,"runner_overlap");
    }
    if let Some(value) = r.quick_request_authority.as_mut() {
        *value = value.trim().to_owned();
        ensure!(value.len() <= 2000 && !value.contains('\0'), "invalid");
    }
    if r.quick_request_authority.is_none() {
        r.quick_request_authority = previous.as_ref().and_then(|p| p.quick_request_authority.clone());
    }
    r.quick_request_authority = r.quick_request_authority.filter(|a| !a.is_empty());
    let launch_changed = previous
        .as_ref()
        .is_some_and(|p| binding_changed || p.session_config != r.session_config);
    let autostart_disabled = previous.is_some_and(|p| p.enabled && !r.enabled);
    if launch_changed || autostart_disabled {
        tx.execute(
            "DELETE FROM work_session_grants WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND (?4 OR NOT EXISTS(
                SELECT 1 FROM work_attempts a JOIN work_manual_runs m
                  ON m.owner_id=a.owner_id AND m.ticket_id=a.ticket_id AND m.generation=a.generation
                WHERE a.owner_id=?1 AND a.session_id=work_session_grants.session_id AND a.phase IN ('starting','running')
                  AND m.hat_id=?2 AND m.project=?3 AND m.cancelled=0
            ))",
            params![o, hat, project, launch_changed],
        )?;
        tx.execute(
            "UPDATE work_attempts SET phase='stopping' WHERE owner_id=?1 AND phase IN ('starting','running')
             AND ticket_id IN (SELECT id FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND project=?3)
             AND (?4 OR NOT EXISTS(SELECT 1 FROM work_manual_runs m WHERE m.owner_id=?1 AND m.ticket_id=work_attempts.ticket_id
                  AND m.generation=work_attempts.generation AND m.hat_id=?2 AND m.project=?3 AND m.cancelled=0))",
            params![o, hat, project, launch_changed],
        )?;
    }
    if launch_changed {
        tx.execute(
            "UPDATE work_manual_runs SET cancelled=1 WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND generation IS NULL AND cancelled=0",
            params![o, hat, project],
        )?;
    }
    let session_config = r.session_config.as_ref().map(serde_json::to_string).transpose()?;
    tx.execute("INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency,quick_request_authority,session_config) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
            ON CONFLICT(owner_id,hat_id,project) DO UPDATE SET host_id=excluded.host_id,agent=excluded.agent,cwd=excluded.cwd,enabled=excluded.enabled,concurrency=excluded.concurrency,quick_request_authority=excluded.quick_request_authority,session_config=excluded.session_config,revision=revision+1",
            params![o,hat,project,r.host_id,r.agent,r.cwd,r.enabled,r.concurrency,r.quick_request_authority,session_config])?;
    r.revision += 1;
    Ok(r)
}

/// Operator-authored answers are immutable history entries. Select a meaningful reply
/// for the operator to review without treating a punctuation-only nudge as scope.
fn previous_answer(
    tx: &rusqlite::Transaction<'_>,
    owner: &str,
    hat: &str,
    ticket: &str,
    version: Option<i64>,
) -> Result<Option<(i64, String)>> {
    let mut stmt = tx.prepare(
        "SELECT version,json_extract(changes,'$.next_action') FROM work_ticket_history
         WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND actor='operator:answer'
           AND (?4 IS NULL OR version=?4) ORDER BY version DESC",
    )?;
    let answers = stmt.query_map(params![owner, hat, ticket, version], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    for row in answers {
        let (version, recorded) = row?;
        if let Some(text) = recorded.as_deref().and_then(|s| s.strip_prefix("Operator response: "))
            && text.chars().any(char::is_alphanumeric)
        {
            return Ok(Some((version, text.to_owned())));
        }
    }
    Ok(None)
}

async fn read_execution(State(state): State<AppState>, Path((hat, id)): Path<(String, String)>) -> Response {
    respond((|| -> Result<Value> {
        let mut c = state.store.conn();
        let tx = c.transaction()?;
        let t = state.store.get_ticket_in(&tx, &hat, &id)?;
        let runner = runner_in(&tx, state.store.owner_id(), &hat, &t.project)?;
        let attempts = super::runner_session::attempts_in(&tx, state.store.owner_id(), &id, i64::MAX, 100)?;
        let stop_verification=tx.query_row("SELECT generation,session_id FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 AND phase='stopping' AND stopping_since<=unixepoch()-180",
            params![state.store.owner_id(),id],|r|Ok(json!({"generation":r.get::<_,i64>(0)?,"session_id":r.get::<_,Option<String>>(1)?}))).optional()?;
        let runtime_question=tx.query_row("SELECT a.session_id,p.pending_id,p.kind FROM work_attempts a JOIN sessions s ON s.owner_id=a.owner_id AND s.id=a.session_id AND s.hat_id=?3 AND s.lifecycle<>'deleted' JOIN pending p ON p.session_id=a.session_id AND p.state='open' AND p.owner_id=a.owner_id AND NOT EXISTS(SELECT 1 FROM answer_queue aq WHERE aq.owner_id=p.owner_id AND aq.session_id=p.session_id AND aq.pending_id=p.pending_id)
            WHERE a.ticket_id=?1 AND a.owner_id=?2 AND a.phase IN ('starting','running') ORDER BY p.opened_event_id,p.pending_id LIMIT 1",params![id,state.store.owner_id(),hat],|r|Ok(json!({"session_id":r.get::<_,String>(0)?,"pending_id":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?}))).optional()?;
        let uncertain:bool=tx.query_row("SELECT coalesce((SELECT effect_pending FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 ORDER BY generation DESC LIMIT 1),0)",params![state.store.owner_id(),id],|r|r.get(0))?;
        let enabled = runner.as_ref().is_some_and(|r| r.enabled);
        let manual = manual_run::state_in(&tx, state.store.owner_id(), &t)?;
        let managed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM work_pilot_members m JOIN work_pilot_runs r ON r.owner_id=m.owner_id AND r.id=m.run_id
            WHERE m.owner_id=?1 AND m.ticket_id=?2 AND r.stopped IS NULL)",params![state.store.owner_id(),id],|row|row.get(0))?;
        let manual_blocker = if super::maintenance::draining(&tx, state.store.owner_id())? {
            Some("Work admission paused for maintenance.")
        } else if managed {
            Some("Managed by plan autopilot. Stop it in Projects before a manual start.")
        } else if manual.is_none() && matches!(t.status.as_str(), "queued" | "paused") && !t.manual_gate {
            manual_run::blocker(&tx, &state.store, &t, runner.as_ref())?.map(|code| {
                manual_run::explanation(code).unwrap_or(match code {
                    "source_hat" => "Runner directory does not belong to this hat",
                    "ticket_active" => "Waiting for the previous session to stop",
                    "effect_uncertain" => "Verify the outcome of the previous external action before starting",
                    _ => "This ticket cannot be started",
                })
            })
        } else {
            None
        };
        let previous = if t.status == "blocked"
            && enabled
            && !uncertain
            && stop_verification.is_none()
            && runtime_question.is_none()
        {
            previous_answer(&tx, state.store.owner_id(), &hat, &id, None)?
                .map(|(version, answer)| json!({"version":version,"answer":answer}))
        } else {
            None
        };
        let projection = super::projection::page(&tx, state.store.owner_id(), &hat, &[&id], |host| {
            state.hub.is_ready(host)
        })?
        .remove(&id)
        .ok_or_else(|| anyhow::anyhow!("ticket_not_found"))?;
        let reason = matches!(t.status.as_str(), "queued" | "working" | "waiting")
            .then_some(projection.label)
            .filter(|_| {
                !matches!(
                    projection.primary_reason,
                    "attempt.running" | "attempt.assigned" | "queue.ready" | "wait.unspecified"
                )
            });
        Ok(
            json!({"origin":crate::work_rules::linked::proof::detail(&tx,&state,&t)?,"enabled":enabled,"runner_revision":runner.as_ref().map(|r| r.revision),"manual_run":manual,"manual_run_blocker":manual_blocker,"instructions":state.store.operator_instructions_in(&tx,&hat,&id)?,"previous_answer":previous,"attempts":attempts,"reason":reason,"projection":projection,"runtime_question":runtime_question,"uncertain_effect":uncertain,"stop_verification":stop_verification,"question":(t.status=="blocked").then_some(t.next_action)}),
        )
    })())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GateDecision {
    request_key: String,
    expected_version: i64,
    note: String,
}

async fn approve_gate(
    State(state): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    ApiJson(decision): ApiJson<GateDecision>,
) -> Response {
    respond((|| {
        let mut conn = state.store.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let approved = gate_in(&state.store, &tx, &hat, &id, decision)?;
        tx.commit()?;
        Ok(approved)
    })())
}

pub(super) fn gate_in(
    store: &crate::store::Store,
    tx: &rusqlite::Transaction<'_>,
    hat: &str,
    id: &str,
    decision: GateDecision,
) -> Result<Ticket> {
    let note = decision.note.trim();
    ensure!(
        !note.is_empty() && note.len() <= 8000 && !note.contains('\0'),
        "invalid"
    );
    let ticket = store.get_ticket_in(tx, hat, id)?;
    ensure!(ticket.manual_gate, "work_gate_state");
    let criteria = ticket
        .criteria
        .into_iter()
        .map(|mut criterion| {
            criterion.evidence = Some(note.to_owned());
            criterion
        })
        .collect();
    let approved = store.update_ticket_in(
        tx,
        hat,
        id,
        "operator:go",
        &UpdateTicket {
            expected_version: decision.expected_version,
            request_key: decision.request_key,
            status: Some("done".into()),
            criteria: Some(criteria),
            result: Some(format!("GO\n\n{note}")),
            ..Default::default()
        },
    )?;
    Ok(approved)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answer {
    expected_version: i64,
    answer: Option<String>,
    previous_answer_version: Option<i64>,
    request_key: String,
    effect_resolution: Option<String>,
}
async fn answer(
    State(state): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    ApiJson(a): ApiJson<Answer>,
) -> Response {
    respond(answer_ticket(&state.store, &hat, &id, a))
}

pub(super) fn answer_ticket(store: &crate::store::Store, hat: &str, id: &str, a: Answer) -> Result<Ticket> {
    let mut c = store.conn();
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let res = answer_in(store, &tx, hat, id, a)?;
    tx.commit()?;
    Ok(res)
}

pub(super) fn answer_in(
    store: &crate::store::Store,
    tx: &rusqlite::Transaction<'_>,
    hat: &str,
    id: &str,
    a: Answer,
) -> Result<Ticket> {
    let actor = match (&a.answer, a.previous_answer_version) {
        (Some(answer), None) if !answer.trim().is_empty() && answer.len() <= 6000 => "operator:answer",
        (None, Some(version)) if version > 0 && a.effect_resolution.is_none() => "operator:resume",
        _ => anyhow::bail!("invalid"),
    };
    let t = store.get_ticket_in(tx, hat, id)?;
    let replay:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM work_ticket_receipts WHERE owner_id=?1 AND hat_id=?2 AND actor=?4 AND request_key=?3)",params![store.owner_id(),hat,a.request_key,actor],|r|r.get(0))?;
    ensure!(replay || !tx.query_row("SELECT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?2 AND ticket_id=?1 AND runtime_pending IS NOT NULL AND phase IN ('starting','running'))",params![id,store.owner_id()],|r|r.get::<_,bool>(0))?,"conflict");
    let uncertain:bool=tx.query_row("SELECT coalesce((SELECT effect_pending FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 ORDER BY generation DESC LIMIT 1),0)",params![store.owner_id(),id],|r|r.get(0))?;
    ensure!(replay || !tx.query_row("SELECT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 AND phase='stopping' AND stopping_since<=unixepoch()-180)",params![store.owner_id(),id],|r|r.get::<_,bool>(0))?,"conflict");
    let resolution = match a.effect_resolution.as_deref() {
        Some("verified_applied") => Some("Verified that the prior operation succeeded. Use the existing result."),
        Some("verified_not_applied") => Some("Verified that the prior operation did not take effect."),
        Some("verified_safe_retry") => Some("Verified that repeating the same operation has a single effect."),
        None => None,
        _ => anyhow::bail!("invalid"),
    };
    ensure!(replay || resolution.is_some() == uncertain, "conflict");
    ensure!(
        replay || (t.status == "blocked" || uncertain && t.status == "paused") && t.version == a.expected_version,
        "conflict"
    );
    let next_action = if let Some(version) = a.previous_answer_version {
        ensure!(
            replay || runner_in(tx, store.owner_id(), hat, &t.project)?.is_some_and(|r| r.enabled),
            "conflict"
        );
        ensure!(replay || !tx.query_row("SELECT EXISTS(SELECT 1 FROM work_attempts a JOIN pending p ON p.session_id=a.session_id AND p.owner_id=a.owner_id
            WHERE a.owner_id=?1 AND a.ticket_id=?2 AND a.phase IN ('starting','running','stopping') AND p.state='open')",
            params![store.owner_id(),id], |r|r.get::<_,bool>(0))?, "conflict");
        let (_, text) = previous_answer(tx, store.owner_id(), hat, id, Some(version))?
            .ok_or_else(|| anyhow::anyhow!("conflict"))?;
        format!("Resume with operator answer from version {version}: {text}")
    } else {
        format!(
            "Operator response: {}{}",
            resolution.map_or(String::new(), |r| format!("{r} ")),
            a.answer.unwrap_or_default()
        )
    };
    apply_answer_in(
        tx,
        store,
        &t,
        actor,
        a.expected_version,
        a.request_key,
        next_action,
        replay,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_answer_in(
    tx: &rusqlite::Transaction<'_>,
    store: &crate::store::Store,
    ticket: &Ticket,
    actor: &str,
    expected_version: i64,
    request_key: String,
    next_action: String,
    replay: bool,
) -> Result<Ticket> {
    let result = store.update_ticket_in(
        tx,
        &ticket.hat_id,
        &ticket.id,
        actor,
        &UpdateTicket {
            expected_version,
            request_key,
            status: Some("queued".into()),
            next_action: Some(next_action),
            ..Default::default()
        },
    )?;
    if !replay {
        tx.execute("UPDATE work_attempts SET budget=0,question=NULL,retry_after=NULL,effect_pending=0 WHERE owner_id=?2 AND ticket_id=?1 AND generation=(SELECT max(generation) FROM work_attempts WHERE owner_id=?2 AND ticket_id=?1)",params![ticket.id,store.owner_id()])?;
    }
    Ok(result)
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct StopConfirmation {
    expected_version: i64,
    generation: i64,
    confirmed: bool,
    evidence: String,
    request_key: String,
}
async fn confirm_stop(
    State(state): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    Extension(authenticated): Extension<Authenticated>,
    ApiJson(req): ApiJson<StopConfirmation>,
) -> Response {
    respond((|| -> Result<Ticket> {
        ensure!(
            req.confirmed
                && !req.evidence.trim().is_empty()
                && req.evidence.len() <= 5000
                && !req.request_key.trim().is_empty()
                && req.request_key.len() <= 128,
            "invalid"
        );
        let store = &state.store;
        let owner = store.owner_id();
        let now = unix_now();
        let mut conn = store.conn();
        let tx = conn.transaction()?;
        ensure!(authenticated.owner_id==owner && tx.query_row("SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE owner_id=?1 AND id_hash=?2 AND expires_at>?3 AND last_step_up_at>?4)",params![owner,authenticated.session_id,now,now-STEP_UP_SECS],|r|r.get::<_,bool>(0))?,"step_up");
        let t = store.get_ticket_in(&tx, &hat, &id)?;
        let payload = serde_json::to_string(&req)?;
        if let Some((old,response))=tx.query_row("SELECT request,response FROM work_stop_verifications WHERE owner_id=?1 AND ticket_id=?2 AND request_key=?3",params![owner,id,req.request_key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()? {
            ensure!(old==payload,"conflict");return Ok(serde_json::from_str(&response)?)
        }
        ensure!(t.version == req.expected_version, "conflict");
        let (session,uncertain):(Option<String>,bool)=tx.query_row("SELECT session_id,effect_pending FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 AND generation=?3 AND phase='stopping' AND stopping_since<=?4",params![owner,id,req.generation,now-180],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.ok_or_else(||anyhow::anyhow!("conflict"))?;
        tx.execute("UPDATE work_attempts SET phase='stopped',runtime_pending=NULL,changed_at=?4 WHERE owner_id=?1 AND ticket_id=?2 AND generation=?3",params![owner,id,req.generation,now])?;
        tx.execute("UPDATE sessions SET close_requested=1 WHERE owner_id=?1 AND id=?2 AND close_requested=0 AND lifecycle IN ('starting','active','parked')",params![owner,session])?;
        let mut saved = store.ticket_fact_in(
            &tx,
            &hat,
            &id,
            "operator",
            "Verified previous session has stopped",
            &json!({"generation":req.generation,"session_id":session,"evidence":req.evidence}),
        )?;
        if saved.status == "blocked" && saved.next_action == super::STOP_QUESTION {
            let (status, next) = if uncertain {
                ("blocked", "Verify the previous external effect before retrying")
            } else {
                (
                    "queued",
                    "Previous session stop verified. Recover the recorded checkpoint",
                )
            };
            saved = super::change(store, &tx, &saved, status, next)?;
        }
        tx.execute("INSERT INTO work_stop_verifications(owner_id,ticket_id,request_key,request,response) VALUES(?1,?2,?3,?4,?5)",params![owner,id,req.request_key,payload,serde_json::to_string(&saved)?])?;
        tx.commit()?;
        Ok(saved)
    })())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Instruction {
    pub(super) expected_version: i64,
    pub(super) request_key: String,
    pub(super) mode: String,
    pub(super) text: String,
    #[serde(default)]
    pub(super) start_now: bool,
}
async fn instruct(
    State(state): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    ApiJson(i): ApiJson<Instruction>,
) -> Response {
    respond(instruct_ticket(&state.store, &hat, &id, i))
}

/// Add to or replace the operator's instructions for the next round. With
/// `start_now`, a waiting or paused ticket is queued so a round starts.
pub(super) fn instruct_ticket(store: &crate::store::Store, hat: &str, id: &str, i: Instruction) -> Result<Ticket> {
    let replace = match i.mode.as_str() {
        "append" => false,
        "replace" => true,
        _ => anyhow::bail!("invalid"),
    };
    let mut c = store.conn();
    let tx = c.transaction()?;
    let mut t = store.ticket_instruction_in(
        &tx,
        hat,
        id,
        &crate::tickets::OperatorInstruction {
            key: &i.request_key,
            expected_version: i.expected_version,
            replace,
            text: &i.text,
        },
    )?;
    ensure!(!i.start_now || !t.manual_gate, "work_gate_state");
    if i.start_now && matches!(t.status.as_str(), "waiting" | "paused") {
        let uncertain: bool = tx.query_row(
            "SELECT coalesce((SELECT effect_pending FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 ORDER BY generation DESC LIMIT 1),0)",
            params![store.owner_id(), id],
            |r| r.get(0),
        )?;
        ensure!(!uncertain, "effect_uncertain");
        t = store.update_ticket_in(
            &tx,
            hat,
            id,
            "operator",
            &UpdateTicket {
                expected_version: t.version,
                request_key: format!("{}-start", i.request_key),
                status: Some("queued".into()),
                next_action: Some("Continue with the operator's latest instructions".into()),
                ..Default::default()
            },
        )?;
    }
    tx.commit()?;
    Ok(t)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Deletion {
    pub(super) expected_version: i64,
}
async fn delete(
    State(state): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    Query(d): Query<Deletion>,
) -> Response {
    respond(delete_ticket(&state.store, &hat, &id, d.expected_version).map(|()| json!({"deleted":true,"id":id})))
}

/// Remove a ticket and everything recorded for it. Its owned source objects
/// are remembered so rule discovery does not recreate the ticket.
pub(super) fn delete_ticket(store: &crate::store::Store, hat: &str, id: &str, expected_version: i64) -> Result<()> {
    let owner = store.owner_id();
    let mut c = store.conn();
    let tx = c.transaction()?;
    let t = store.get_ticket_in(&tx, hat, id)?;
    ensure!(t.version == expected_version, "conflict");
    let active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 AND phase IN ('reserved','starting','running','stopping'))",
        params![owner, id],
        |r| r.get(0),
    )?;
    ensure!(t.status != "working" && !active, "ticket_active");
    let children: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND parent_id=?3)",
        params![owner, hat, id],
        |r| r.get(0),
    )?;
    ensure!(!children, "ticket_has_children");
    let dependents: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_ticket_dependencies WHERE owner_id=?1 AND dependency_id=?2)",
        params![owner, id],
        |r| r.get(0),
    )?;
    ensure!(!dependents, "ticket_has_dependents");
    tx.execute(
        "INSERT OR IGNORE INTO work_deleted_sources(owner_id,hat_id,url)
         SELECT ?1,?2,url FROM native_work_links WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND owns_object=1",
        params![owner, hat, id],
    )?;
    if let Some(source) = &t.source {
        tx.execute(
            "INSERT OR IGNORE INTO work_deleted_sources(owner_id,hat_id,url) VALUES(?1,?2,?3)",
            params![
                owner,
                hat,
                crate::work_rules::normalized(&source.url).unwrap_or_else(|_| source.url.clone())
            ],
        )?;
    }
    ensure!(
        tx.execute(
            "DELETE FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND id=?3",
            params![owner, hat, id]
        )? == 1,
        "conflict"
    );
    tx.commit()?;
    Ok(())
}
