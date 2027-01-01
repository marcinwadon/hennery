use super::*;
use crate::{
    AppState,
    api::{error, internal},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hennery_kernel::json::ApiJson;
use serde::Deserialize;

pub fn router(state: AppState) -> Router {
    let routes = Router::new()
        .route("/api/hats/{hat}/tickets", get(list).post(create))
        .route("/api/hats/{hat}/tickets/reviewed", post(reviewed))
        .route(
            "/api/hats/{hat}/ticket-categories",
            get(categories).post(change_category),
        )
        .route("/api/hats/{hat}/tickets/{id}/history", get(history))
        .route("/api/hats/{hat}/tickets/{id}/results", get(results))
        .route("/api/hats/{hat}/tickets/{id}", get(read).patch(update))
        .layer(DefaultBodyLimit::max(128 * 1024));
    hennery_kernel::auth::operator_only(routes, state.operator.clone())
        .layer(middleware::map_response(|mut response: Response| async move {
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("private, no-store"),
            );
            response
        }))
        .with_state(state)
}

fn fail(e: anyhow::Error) -> Response {
    let code = e.to_string();
    let (status, msg) = match code.as_str() {
        "source_conflict" => (
            StatusCode::CONFLICT,
            "This source already belongs to a different project",
        ),
        "ticket_not_found" => (StatusCode::NOT_FOUND, "Ticket or hat not found"),
        "ticket_conflict" => (StatusCode::CONFLICT, "Ticket changed; reload before applying this edit"),
        "ticket_request_conflict" => (
            StatusCode::CONFLICT,
            "This request key has already been used for another operation",
        ),
        "ticket_children_incomplete" => (
            StatusCode::CONFLICT,
            "Resolve child tickets before completing this ticket",
        ),
        "ticket_parent_cancelled" => (StatusCode::CONFLICT, "Reopen the cancelled parent first"),
        "ticket_evidence_required" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "A result and evidence for each acceptance criterion are required",
        ),
        "ticket_next_action_required" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Specify what will move this ticket forward",
        ),
        "archive_open_ticket" => (StatusCode::UNPROCESSABLE_ENTITY, "Only closed tickets can be archived"),
        "invalid_ticket_parent" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Parent must be in the same project and cannot be a descendant",
        ),
        "ticket_result_unavailable" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Provide the result text, a readable Hennery artifact revision, or confirm access to the external result",
        ),
        "invalid_result_check" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "An operator can report an external result check with a note",
        ),
        "ticket_unchanged" => (StatusCode::UNPROCESSABLE_ENTITY, "No changes to save"),
        "invalid_ticket_dependencies" | "ticket_dependency_cycle" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Dependencies must be distinct tickets in this hat and cannot form a cycle",
        ),
        "ticket_dependency_incomplete" => (StatusCode::CONFLICT, "Required tickets are still open"),
        "ticket_scope_confirmation" => (StatusCode::CONFLICT, "The operator must confirm the revised scope"),
        "work_gate_state" => (StatusCode::CONFLICT, "Use Approve GO for a manual gate"),
        "ticket_assignment_required" => (StatusCode::CONFLICT, "A running ticket requires an assigned session"),
        "ticket_active_attempt" => (StatusCode::CONFLICT, "Wait for the current attempt to stop"),
        "ticket_effect_uncertain" => (
            StatusCode::CONFLICT,
            "Resolve the previous external effect before continuing",
        ),
        "ticket_requires_answer" => (StatusCode::CONFLICT, "Answer the open decision before continuing"),
        "invalid_ticket" => (StatusCode::BAD_REQUEST, "Invalid ticket fields"),
        _ => return internal(e),
    };
    error(status, &code, msg)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default)]
    daily: bool,
    after: Option<String>,
    limit: Option<usize>,
}

async fn list(State(s): State<AppState>, Path(hat): Path<String>, Query(q): Query<Page>) -> Response {
    if q.daily {
        return crate::work_runner::daily::summary(
            &s,
            &hat,
            q.after.as_deref().unwrap_or_default(),
            q.limit.unwrap_or(100),
        );
    }
    match s.store.ticket_page_with_host(
        &hat,
        q.after.as_deref().unwrap_or_default(),
        q.limit.unwrap_or(100),
        Some(&|host| s.hub.is_ready(host)),
    ) {
        Ok(page) => Json(page).into_response(),
        Err(e) => fail(e),
    }
}
async fn read(State(s): State<AppState>, Path((hat, id)): Path<(String, String)>) -> Response {
    match s
        .store
        .get_ticket_with_host(&hat, &id, Some(&|host| s.hub.is_ready(host)))
    {
        Ok(t) => Json(t).into_response(),
        Err(e) => fail(e),
    }
}
#[derive(Deserialize)]
struct HistoryPage {
    before: Option<i64>,
    limit: Option<usize>,
}
async fn history(
    State(s): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    Query(q): Query<HistoryPage>,
) -> Response {
    match s.store.ticket_history(&hat, &id, q.before, q.limit.unwrap_or(100)) {
        Ok(v) => Json(v).into_response(),
        Err(e) => fail(e),
    }
}
#[derive(Deserialize)]
struct ResultQuery {
    before: Option<i64>,
}
async fn results(
    State(s): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    Query(q): Query<ResultQuery>,
) -> Response {
    match s.store.ticket_results(&hat, &id, q.before) {
        Ok(page) => Json(page).into_response(),
        Err(e) => fail(e),
    }
}
async fn create(State(s): State<AppState>, Path(hat): Path<String>, ApiJson(i): ApiJson<CreateTicket>) -> Response {
    match s.store.create_ticket(&hat, "operator", &i) {
        Ok(t) => Json(t).into_response(),
        Err(e) => fail(e),
    }
}
async fn update(
    State(s): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    ApiJson(i): ApiJson<UpdateTicket>,
) -> Response {
    match s.store.update_ticket(&hat, &id, "operator", &i) {
        Ok(t) => Json(t).into_response(),
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
struct Reviewed {
    tickets: Vec<ReadThrough>,
}
#[derive(Deserialize)]
struct ReadThrough {
    id: String,
    version: i64,
}
async fn reviewed(State(s): State<AppState>, Path(hat): Path<String>, ApiJson(i): ApiJson<Reviewed>) -> Response {
    let versions = i.tickets.into_iter().map(|t| (t.id, t.version)).collect::<Vec<_>>();
    match s.store.mark_tickets_reviewed(&hat, &versions) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
struct ProjectQuery {
    project: String,
}
async fn categories(State(s): State<AppState>, Path(hat): Path<String>, Query(q): Query<ProjectQuery>) -> Response {
    match s.store.ticket_categories(&hat, &q.project) {
        Ok(c) => Json(c).into_response(),
        Err(e) => fail(e),
    }
}
async fn change_category(
    State(s): State<AppState>,
    Path(hat): Path<String>,
    ApiJson(i): ApiJson<CategoryChange>,
) -> Response {
    match s.store.change_ticket_category(&hat, &i) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => fail(e),
    }
}
