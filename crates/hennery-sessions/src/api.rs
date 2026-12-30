//! Session REST and SSE endpoints (ACP core §9), walking-skeleton subset.

use crate::AppState;
use crate::content::{self, Refusal};
use crate::hub::{RequestError, Undo};
use crate::prompt_receipts::{PromptAdmission, PromptReceipt, PromptRequestKey};
use crate::resolve::{NotResolved, OnHost, resolve_on_host};
use crate::store::{
    AnswerSubmission, Cursor, Deletion, HostForgets, LIFECYCLES, LIST_DEFAULT_LIMIT, LIST_MAX_LIMIT, ListQuery,
    McpContext, Reassign, ResumeRequest, SessionRow, Store, Unattached,
};
use axum::extract::{DefaultBodyLimit, Extension, Path, Query, State};
use axum::handler::Handler;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use futures::stream::{self, Stream, StreamExt};
use hennery_kernel::hats::{Resolution, SessionHat};
use hennery_kernel::json::ApiJson;
use hennery_kernel::operator::Authenticated;
use hennery_kernel::secret::unix_now;
use hennery_proto::frames::{Capability, CollectorFrame, HookDelivery, Indexed, SessionBody, SessionConfig};
use hennery_proto::rest::{
    AGENT_MAX_JSON_BYTES, AnswerRequest, AnswerResponse, ApiError, CancelResponse, ConfigRequest, DeleteResult,
    EventDto, HostRemovalItem, LifecycleResponse, NewLikeThisResponse, OpenTurn, PendingItem, PromptRequest,
    PromptResponse, SessionDetail, SessionLeftovers, StartSessionRequest, StartSessionResponse, UpdateSessionRequest,
    json_width,
};
use serde::Deserialize;
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;

const START_TIMEOUT: Duration = Duration::from_secs(90);
/// At least the WebSocket read deadline, so a half-open socket is detected
/// before the request gives up (ACP core §3.4). Public for tests that wait
/// on a prompt as long as the collector would.
pub const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);
/// `park_session` / `close_session` (ACP core §3.4).
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(60);
/// `cancel_turn` (ACP core §3.4). The host stops an adapter that ignores the
/// cancel well before this (`hennery_host::session::CANCEL_GRACE`).
const CANCEL_TIMEOUT: Duration = Duration::from_secs(60);
/// `set_config` (ACP core §3.4). The host answers a switch the adapter
/// leaves hanging well before this (`hennery_host::session::CONFIG_TIMEOUT`).
const CONFIG_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(test)]
#[path = "prompt_receipts_api_tests.rs"]
mod prompt_receipts_tests;

// ACP core §3.4: every state-changing request waits at least the read
// deadline, so on a live connection its fact or rejection arrives first and
// a half-open socket is dropped before the request gives up. `Duration`'s
// `>` is not const.
const _: () = assert!(
    START_TIMEOUT.as_millis() > crate::ws::READ_TIMEOUT.as_millis()
        && PROMPT_TIMEOUT.as_millis() > crate::ws::READ_TIMEOUT.as_millis()
        && TEARDOWN_TIMEOUT.as_millis() > crate::ws::READ_TIMEOUT.as_millis()
        && CANCEL_TIMEOUT.as_millis() > crate::ws::READ_TIMEOUT.as_millis()
        && CONFIG_TIMEOUT.as_millis() > crate::ws::READ_TIMEOUT.as_millis(),
    "every request timeout must exceed the host connection's read deadline"
);

// Plan 6a: a prompt the route accepts fits in one frame to its host, with
// room for the frame's own fields.
const _: () = assert!(
    content::PROMPT_BODY_LIMIT + (1 << 20) <= crate::ws::MAX_FRAME,
    "a prompt request's body must fit in a host frame"
);

/// Every route here is an operator's (kernel spec §3.3).
pub fn router(state: AppState) -> Router {
    let routes = Router::new()
        .route("/api/workspaces", get(crate::workspaces::inventory))
        .route("/api/workspaces/{id}/prepare", post(crate::workspaces::prepare))
        .route(
            "/api/workspaces/{id}/discard",
            post(crate::workspaces::discard.layer(middleware::from_fn(hennery_kernel::auth::require_step_up))),
        )
        .route("/api/workspace-preview", post(crate::workspaces::preview))
        .route(
            "/api/workspace-profile",
            get(crate::workspaces::read_profile)
                .put(crate::workspaces::save_profile.layer(middleware::from_fn(hennery_kernel::auth::require_step_up))),
        )
        .route("/api/sessions", post(start_session).get(list_sessions))
        // Step-up is layered on `delete` alone (`Handler::layer`, as in
        // hats.rs), so GET and PATCH are as they were; PATCH checks it
        // itself when it names a hat (plan 5d decision 2).
        .route(
            "/api/sessions/{id}",
            get(session_detail)
                .patch(update_session)
                .delete(delete_session.layer(middleware::from_fn(hennery_kernel::auth::require_step_up))),
        )
        .route("/api/sessions/{id}/leftovers", get(session_leftovers))
        .route("/api/sessions/{id}/workspace", get(crate::workspaces::detail))
        .route("/api/sessions/{id}/archive", post(crate::workspaces::archive))
        .route("/api/sessions/{id}/resume", post(resume))
        .route("/api/sessions/{id}/new-like-this", post(new_like_this))
        // The one route that reads more than axum's default 2 MB (plan 6a).
        .route(
            "/api/sessions/{id}/prompt",
            post(prompt).layer(DefaultBodyLimit::max(content::PROMPT_BODY_LIMIT)),
        )
        .route("/api/sessions/{id}/continue-at", post(continue_at))
        .route("/api/sessions/{id}/queue", get(prompt_queue))
        .route("/api/sessions/{id}/queue/{queue_id}/steer", post(steer_queued_prompt))
        .route("/api/sessions/{id}/queue/{queue_id}/retry", post(retry_queued_prompt))
        .route(
            "/api/sessions/{id}/queue/{queue_id}",
            axum::routing::patch(edit_queued_prompt).delete(remove_queued_prompt),
        )
        .route("/api/sessions/{id}/scheduled-turns", get(scheduled_turns))
        .route(
            "/api/sessions/{id}/scheduled-turns/{turn}",
            axum::routing::patch(edit_scheduled_turn).delete(cancel_scheduled_turn),
        )
        .route(
            "/api/sessions/{id}/scheduled-turns/{turn}/run",
            post(run_scheduled_turn),
        )
        .route("/api/sessions/{id}/cancel", post(cancel))
        .route("/api/sessions/{id}/park", post(park))
        .route("/api/sessions/{id}/idle-hold", get(idle_hold).patch(set_idle_pin))
        .route("/api/sessions/{id}/close", post(close))
        .route("/api/sessions/{id}/catalog", get(catalog))
        .route("/api/sessions/{id}/usage", get(session_usage))
        .route(
            "/api/sessions/{id}/cache-retention",
            axum::routing::patch(cache_retention),
        )
        .route("/api/sessions/{id}/config", post(set_config))
        .route("/api/sessions/{id}/pending/{pending_id}/answer", post(answer))
        .route("/api/sessions/{id}/events", get(events))
        .route("/api/stream/sessions/{id}", get(stream_session))
        .route("/api/attachments/{sha256}", get(attachment))
        .route(
            "/api/hats/{id}/auto-continue",
            get(auto_continue).put(set_auto_continue),
        )
        .route(
            "/api/hats/{id}/scheduled-turns",
            get(scheduled_turns_setting).put(set_scheduled_turns_setting),
        )
        .route("/api/settings/attachments", get(attachment_usage))
        .route("/api/usage/accounts", get(crate::account_usage::accounts))
        .route("/api/usage/accounts/refresh", post(crate::account_usage::refresh))
        .route("/api/settings/host-removals", get(host_removals))
        .route(
            "/api/settings/host-removals/{id}",
            axum::routing::delete(
                dismiss_host_removal.layer(middleware::from_fn(hennery_kernel::auth::require_step_up)),
            ),
        );
    hennery_kernel::auth::operator_only(routes, state.operator.clone()).with_state(state)
}

async fn idle_hold(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    idle_hold_response(state.store.idle_hold(&id))
}

async fn session_usage(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.session_usage(&id) {
        Ok(Some(usage)) => Json(usage).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "session not found"),
        Err(err) => internal(err),
    }
}
async fn cache_retention(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<hennery_proto::usage::SetCacheRetention>,
) -> Response {
    match state.store.session_usage(&id) {
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "session not found"),
        Err(err) => return internal(err),
        _ => {}
    }
    match state.store.set_cache_retention(&id, request.requested) {
        Ok(true) => session_usage(State(state), Path(id)).await,
        Ok(false) => error(
            StatusCode::CONFLICT,
            "cache_retention_unavailable",
            "this runtime does not support a cache-retention request",
        ),
        Err(err) => internal(err),
    }
}

async fn set_idle_pin(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<hennery_proto::rest::SetIdlePinRequest>,
) -> Response {
    idle_hold_response(state.store.set_idle_pin(&id, request.pinned))
}

fn idle_hold_response(result: anyhow::Result<Option<hennery_proto::rest::IdleHoldState>>) -> Response {
    match result {
        Ok(Some(state)) => Json(state).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "session not found"),
        Err(error) => {
            tracing::error!(%error, "idle hold failed");
            self::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                "idle hold unavailable",
            )
        }
    }
}

pub(crate) fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(ApiError {
            code: code.into(),
            message: message.into(),
            session_id: None,
        }),
    )
        .into_response()
}

/// Like `error`, but with a `session_id` the caller can otherwise have no
/// way to learn (e.g. a session start whose delivery is unknown: the
/// session was created and may still start, but a 202 never arrived).
fn error_with_session(status: StatusCode, code: &str, message: impl Into<String>, session_id: String) -> Response {
    (
        status,
        Json(ApiError {
            code: code.into(),
            message: message.into(),
            session_id: Some(session_id),
        }),
    )
        .into_response()
}

pub(crate) fn internal(err: anyhow::Error) -> Response {
    tracing::error!(error = %err, "internal error");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "internal error")
}

fn request_failed(err: RequestError) -> Response {
    request_failed_for_session(err, None)
}

fn request_failed_for_session(err: RequestError, session_id: Option<String>) -> Response {
    let refuse = |status, code: &str, message: &str| match &session_id {
        Some(id) => error_with_session(status, code, message, id.clone()),
        None => error(status, code, message),
    };
    match err {
        RequestError::NotConnected => refuse(StatusCode::CONFLICT, "host_offline", "the host is not connected"),
        RequestError::Rejected { code, message } => {
            let status = match code.as_str() {
                "not_attached" | "turn_in_progress" | "not_running" | "unknown_option" | "images_unsupported" => {
                    StatusCode::CONFLICT
                }
                // The host's own refusal of the servers answers as the
                // hub's does (`McpUndeliverable` below): one status for
                // the code on every path (api-8e-8f, item 14).
                MCP_UNDELIVERABLE | crate::mcp_source::UNSUPPORTED | HOOK_SETS_UNSUPPORTED => StatusCode::CONFLICT,
                "unknown_agent" | "start_failed" => StatusCode::BAD_GATEWAY,
                "invalid" => StatusCode::BAD_REQUEST,
                _ => StatusCode::BAD_GATEWAY,
            };
            // The host's words, which can quote what the agent printed
            // (plan 8e decision 11).
            refuse(status, &code, &crate::redact::shown(&message))
        }
        RequestError::DeliveryUnknown => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "delivery_unknown",
            "host disconnected; delivery unknown",
        ),
        // Probes only (`Hub::probe`), which the probe routes answer
        // themselves (`projects::probe_failed`): unreachable here.
        RequestError::Unsupported => refuse(StatusCode::CONFLICT, "unsupported", "the host does not support this"),
        RequestError::Busy => refuse(StatusCode::SERVICE_UNAVAILABLE, "busy", "the host is busy; try again"),
        // The hub refused to send a start or resume its servers; the
        // route has failed the session it left `starting` (plan 8e).
        RequestError::McpSourceUnsupported => refuse(
            StatusCode::CONFLICT,
            crate::mcp_source::UNSUPPORTED,
            "this host/profile cannot honor the hat's MCP source policy",
        ),
        RequestError::McpUndeliverable => refuse(
            StatusCode::CONFLICT,
            "mcp_isolation_unavailable",
            "the host cannot keep this agent's session to its MCP servers",
        ),
        // The hub refused to send a start or resume its hook sets, as for
        // the servers above (skills spec §8).
        RequestError::HookSetsUnsupported => refuse(
            StatusCode::CONFLICT,
            HOOK_SETS_UNSUPPORTED,
            "the host cannot apply the hook sets assigned to it",
        ),
    }
}

/// A resume answers like a start (decision 3): whatever code the host
/// rejects it with, the session is marked `failed` with that code and the
/// answer is 502 with it, so the answer and the session agree, except the
/// host's refusal of its MCP servers, which is 409 as on every path (plan
/// 8e). An offline host and an unknown delivery answer as for any other
/// request.
fn resume_failed(err: RequestError) -> Response {
    match err {
        RequestError::Rejected { code, message } => {
            let status =
                if code == MCP_UNDELIVERABLE || code == crate::mcp_source::UNSUPPORTED || code == HOOK_SETS_UNSUPPORTED
                {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::BAD_GATEWAY
                };
            error(status, &code, crate::redact::shown(&message))
        }
        other => request_failed(other),
    }
}

/// Why a session cannot start or resume where it would, and the answer
/// each gives.
pub(crate) enum Unplaceable {
    /// Its cwd did not resolve on its host.
    NotResolved(NotResolved),
    /// 400 `invalid_cwd`: the canonical cwd is not a directory there.
    NotADirectory(String),
    /// 409 `hat_ambiguous`: a rule (this prefix) that misses only by case makes its hat
    /// doubtful (plan 5c decision 3).
    Ambiguous(String),
    /// 404: no such host.
    UnknownHost,
    Internal(anyhow::Error),
}

impl IntoResponse for Unplaceable {
    fn into_response(self) -> Response {
        match self {
            Self::NotResolved(why) => why.into_response(),
            Self::NotADirectory(cwd) => error(
                StatusCode::BAD_REQUEST,
                "invalid_cwd",
                format!("{cwd:?} is not a directory on that host"),
            ),
            Self::Ambiguous(prefix) => error(
                StatusCode::CONFLICT,
                "hat_ambiguous",
                format!(
                    "the rule for {prefix:?} matches this path only in another case (the directory was made or renamed since the rule was saved): save the host's rules again with the path as it is now"
                ),
            ),
            Self::UnknownHost => error(StatusCode::NOT_FOUND, "not_found", "no such host"),
            Self::Internal(err) => internal(err),
        }
    }
}

/// The hat a session whose canonical cwd is `cwd` gets on `host_id`
/// (umbrella §8.2), unless a rule that misses only by case makes it doubtful.
fn session_hat(state: &AppState, host_id: &str, cwd: &str) -> Result<Resolution, Unplaceable> {
    match state.hosts.session_hat(host_id, cwd) {
        Ok(Some(SessionHat::Decided(resolution))) => Ok(resolution),
        Ok(Some(SessionHat::Ambiguous(rule))) => Err(Unplaceable::Ambiguous(rule.prefix)),
        Ok(None) => Err(Unplaceable::UnknownHost),
        Err(err) => Err(Unplaceable::Internal(err)),
    }
}

/// A cwd as its host resolved it, if it is a directory there.
async fn session_cwd(state: &AppState, host_id: &str, cwd: &str) -> Result<OnHost, Unplaceable> {
    let on_host = resolve_on_host(state, host_id, cwd)
        .await
        .map_err(Unplaceable::NotResolved)?;
    if !on_host.is_dir {
        return Err(Unplaceable::NotADirectory(on_host.canonical));
    }
    Ok(on_host)
}

/// Start a session (ACP core §4.3): its cwd is resolved on its host, its
/// hat decided by that host's rules, and both stored before the host is
/// asked to start anything (umbrella §8.2). The client never names a hat.
/// A host that is not connected and reconciled gets no session at all
/// (plan 5c decision 2).
/// The `host_offline` answer to a start on a host that has not connected
/// since it was paired.
const NEVER_CONNECTED: &str = "the host has not connected since it was paired; on its first start a host installs its \
     agents (a few hundred MB) before it connects, which can take minutes, so try again once the Hosts view shows it \
     connected";

#[derive(serde::Deserialize)]
struct WorkspaceStart {
    #[serde(flatten)]
    session: StartSessionRequest,
    workspace: Option<WorkspaceChoice>,
}
/// A new worktree, or a kept one (`{"existing": "<workspace id>"}`) whose
/// preparation failed: "Start without it".
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum WorkspaceChoice {
    Existing(ExistingWorkspace),
    New(WorkspaceOptions),
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ExistingWorkspace {
    existing: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceOptions {
    base: String,
    #[serde(default)]
    files: Vec<String>,
    command: Option<String>,
}

/// A worktree that could not be provided: a kept one whose preparation failed
/// is a 409 `workspace_prep_failed` carrying it, so the start can go on there.
pub(crate) fn workspace_refusal(err: anyhow::Error) -> Response {
    match err.downcast::<crate::workspaces::PreparationFailed>() {
        Ok(failed) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "code": "workspace_prep_failed",
                "message": failed.0.error,
                "workspace": failed.0,
            })),
        )
            .into_response(),
        Err(err) => error(StatusCode::CONFLICT, "workspace_failed", err.to_string()),
    }
}

/// The directory a start happens in, once its worktree choice is honoured.
async fn workspace_cwd(
    state: &AppState,
    auth: &Authenticated,
    host_id: &str,
    cwd: &str,
    choice: WorkspaceChoice,
) -> Result<String, Box<Response>> {
    match choice {
        WorkspaceChoice::Existing(kept) => crate::workspaces::adopt(state, host_id, cwd, &kept.existing)
            .await
            .map_err(|err| Box::new(error(StatusCode::CONFLICT, "workspace_failed", err.to_string()))),
        WorkspaceChoice::New(workspace) => {
            if workspace.command.is_some() && !auth.stepped_up(hennery_kernel::secret::unix_now()) {
                return Err(Box::new(hennery_kernel::auth::step_up_required()));
            }
            crate::workspaces::provision(
                state,
                crate::workspaces::CreateRequest {
                    id: None,
                    host_id: host_id.to_owned(),
                    cwd: cwd.to_owned(),
                    base: workspace.base,
                    files: workspace.files,
                    command: workspace.command,
                },
                true,
            )
            .await
            .map_err(|err| Box::new(workspace_refusal(err)))
        }
    }
}

async fn start_session(
    State(state): State<AppState>,
    Extension(auth): Extension<Authenticated>,
    ApiJson(mut req): ApiJson<WorkspaceStart>,
) -> Response {
    if let Some(choice) = req.workspace {
        match workspace_cwd(&state, &auth, &req.session.host_id, &req.session.cwd, choice).await {
            Ok(cwd) => req.session.cwd = cwd,
            Err(response) => return *response,
        }
    }
    start_in_hat(state, req.session, None, None).await
}

/// Copy only the last reported launch settings. Normal creation gives this
/// session its own history, family identity, MCP delivery, title and idle hold.
async fn new_like_this(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Extension(auth): Extension<Authenticated>,
    body: axum::body::Bytes,
) -> Response {
    let options: Option<WorkspaceChoice> = if body.is_empty() {
        None
    } else {
        match serde_json::from_slice(&body) {
            Ok(options) => options,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid", "invalid workspace options"),
        }
    };
    let source = match state.store.find_session(&id) {
        Ok(Some(source)) => source,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    };
    if source.agent_session_id.is_none() || source.config.is_empty() {
        return error(
            StatusCode::CONFLICT,
            "configuration_unavailable",
            "the source session has no reported configuration to copy; start a session with reviewed settings instead",
        );
    }
    let cwd = if let Some(choice) = options {
        match workspace_cwd(&state, &auth, &source.host_id, &source.cwd, choice).await {
            Ok(cwd) => cwd,
            Err(response) => return *response,
        }
    } else {
        source.cwd
    };
    start_in_hat(
        state,
        StartSessionRequest {
            protocol_explicit: true,
            host_id: source.host_id,
            agent: source.agent,
            cwd,
            config: source.config,
        },
        Some(source.hat_id),
        None,
    )
    .await
}

pub(crate) async fn start_in_hat(
    state: AppState,
    mut req: StartSessionRequest,
    expected_hat: Option<String>,
    external: Option<crate::external_control::Command>,
) -> Response {
    if !req.config.cache_retention.is_inherit() && !state.hub.has_capability(&req.host_id, Capability::CacheRetention) {
        return error(
            StatusCode::CONFLICT,
            "cache_retention_unavailable",
            "this host does not support cache-retention requests",
        );
    }
    // What a list item shows must be bounded (plan 6b, the review's A1): a
    // paired host's id, and an agent's name within its cap. Refused before
    // any session exists.
    if json_width(&req.agent) > AGENT_MAX_JSON_BYTES {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid",
            format!("an agent's name is at most {AGENT_MAX_JSON_BYTES} bytes"),
        );
    }
    match state.hosts.host(&req.host_id) {
        // Never connected, no `hello` on record and not connected now
        // (smoke test #1, F1): a host's first start installs its agents
        // before it connects, so say that rather than only "not connected".
        Ok(Some(host)) if host.last_seen_at.is_none() && !state.hub.is_ready(&req.host_id) => {
            return error(StatusCode::CONFLICT, "host_offline", NEVER_CONNECTED);
        }
        Ok(Some(_)) => {}
        Ok(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "unknown_host",
                "no host is paired with that id",
            );
        }
        Err(err) => return internal(err),
    }
    let cwd = match session_cwd(&state, &req.host_id, &req.cwd).await {
        Ok(on_host) => on_host.canonical,
        Err(why) => return why.into_response(),
    };
    let hat = match session_hat(&state, &req.host_id, &cwd) {
        Ok(hat) => hat,
        // Unpaired since the check above: the same answer as that check.
        Err(Unplaceable::UnknownHost) => {
            return error(
                StatusCode::BAD_REQUEST,
                "unknown_host",
                "no host is paired with that id",
            );
        }
        Err(why) => return why.into_response(),
    };
    if expected_hat.as_ref().is_some_and(|expected| *expected != hat.hat_id) {
        return error(
            StatusCode::CONFLICT,
            "hat_mismatch",
            "the project now belongs to a different hat; review its path rules before starting a session like this one",
        );
    }
    // What a new session gets (redesign 2026-12 §9): Host > All hats > hat >
    // session. The launcher composes that itself from the saved values and
    // says "agent default" by leaving a field out, so a start from the web
    // is sent as it came (as in 0.18.0). An external `session_create` names
    // only what it chose: the saved values, the hat's over the owner's, fill
    // in underneath. An agent's own create and Work fill in before they get
    // here; clones carry their source's configuration and are left alone.
    if external.as_ref().is_some_and(|c| c.tool == "session_create") {
        match state.hosts.effective_session_defaults(&hat.hat_id, &req.agent) {
            Ok(Some(defaults)) => {
                // What the host's saved catalogue for the folder does not
                // offer is left to the agent, as the launcher leaves it.
                let defaults = match state
                    .store
                    .saved_runtime_catalog(&req.host_id, &hat.hat_id, &cwd, &req.agent)
                {
                    Ok(catalog) => offered_defaults(&catalog, defaults),
                    Err(_) => defaults,
                };
                fill_defaults(&mut req.config, defaults, req.protocol_explicit);
            }
            Ok(None) => {}
            Err(err) => return internal(err),
        }
    }
    let mcp_context = match mcp_context(&state, &req.host_id, &req.agent) {
        Ok(context) => context,
        Err(err) => return internal(err),
    };
    let hooks = match hook_delivery(&state, &req.host_id) {
        Ok(hooks) => hooks,
        Err(err) => return internal(err),
    };
    let session_id = external
        .as_ref()
        .map(|c| c.session_id.clone())
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let mcp = match state.store.create_session_authorized(
        &session_id,
        &req.host_id,
        &req.agent,
        &cwd,
        &hat.hat_id,
        hat.rule_id.as_deref(),
        mcp_context,
        external.as_ref(),
    ) {
        Ok(Some(mcp)) => mcp,
        // The hat resolved before its purge froze it (plan 9c decision 10c),
        // or before its host list left this host out.
        Ok(None) => {
            return match state.hosts.is_frozen(&hat.hat_id) {
                Ok(true) => hat_purging(&state, &hat.hat_id),
                Ok(false) => hat_not_allowed(&state, &hat.hat_id, &req.host_id),
                Err(err) => internal(err),
            };
        }
        Err(err) if err.is::<crate::mcp_source::Unsupported>() => {
            return error(
                StatusCode::CONFLICT,
                crate::mcp_source::UNSUPPORTED,
                "this host/profile cannot honor the hat's MCP source policy",
            );
        }
        Err(err) => return internal(err),
    };
    let request_id = mcp.request_id();
    if let Err(err) = state.store.initial_retention(&session_id, req.config.cache_retention) {
        return internal(err);
    }
    if let Err(err) = state.store.expect_initial_configuration(&session_id, &req.config) {
        return internal(err);
    }
    let copied_config = expected_hat.as_ref().map(|_| req.config.clone());
    let frame = CollectorFrame::StartSession {
        request_id: request_id.clone(),
        session_id: session_id.clone(),
        // A session minted just now has nothing committed.
        committed_seq: 0,
        agent: req.agent,
        cwd,
        config: req.config,
        // The hat just stored, and what it was given (plan 8e).
        hat_id: hat.hat_id.clone(),
        mcp: mcp.frame(),
        hooks,
    };
    let undo = Undo::Start {
        session_id: session_id.clone(),
    };
    match crate::external_control::guarded_request(
        &state,
        external.as_ref(),
        "start",
        &request_id,
        state
            .hub
            .request_with_undo(&req.host_id, &request_id, frame, START_TIMEOUT, undo),
    )
    .await
    {
        Ok(_) => match copied_config {
            Some(config) => (
                StatusCode::ACCEPTED,
                Json(NewLikeThisResponse {
                    session_id,
                    hat_id: hat.hat_id,
                    config,
                }),
            )
                .into_response(),
            None => (StatusCode::ACCEPTED, Json(StartSessionResponse { session_id })).into_response(),
        },
        // The session was created and may still start; without its id here,
        // the caller would have no way to look it up (ACP core §3.4).
        Err(RequestError::DeliveryUnknown) => error_with_session(
            StatusCode::SERVICE_UNAVAILABLE,
            "delivery_unknown",
            "host disconnected; delivery unknown",
            session_id,
        ),
        // Never sent.
        Err(
            err @ (RequestError::NotConnected
            | RequestError::McpUndeliverable
            | RequestError::McpSourceUnsupported
            | RequestError::HookSetsUnsupported),
        ) => {
            if expected_hat.is_some() {
                if let Err(e) = state.store.mark_failed(&session_id, not_sent_reason(&err)) {
                    return internal(e);
                }
                request_failed_for_session(err, Some(session_id))
            } else {
                start_not_sent(&state, &session_id, err)
            }
        }
        // The socket task has already failed the session with the host's
        // code (`Undo::Start`).
        Err(err) => request_failed_for_session(err, expected_hat.map(|_| session_id)),
    }
}

/// Every model, mode and axis the request leaves unset takes the saved
/// default; what it names wins. Cache retention is not a saved default.
/// The saved values a start fills in from, less a model or an axis the
/// host's saved catalogue for the folder knows and does not offer any more:
/// the agent's own value applies there, as the launcher lets it ("Saved X
/// is unavailable on this host; using agent default"). A value of the
/// security profile (the mode, a security axis) stays and is requested: the
/// host must confirm it. Without a saved catalogue everything stays.
pub(crate) fn offered_defaults(
    catalog: &hennery_proto::delegation_host::HostCatalog,
    mut defaults: SessionConfig,
) -> SessionConfig {
    use hennery_proto::frames::ConfigValue;
    if catalog.config_options.is_empty() {
        return defaults;
    }
    let security = |key: &str| key == "mode" || catalog.security.axes.contains_key(key);
    use crate::delegation_runtime::Offers;
    let offered = |key: &str, value: &ConfigValue| catalog.offers(key, value);
    if defaults
        .model
        .as_ref()
        .is_some_and(|model| !offered("model", &ConfigValue::Id(model.clone())))
    {
        defaults.model = None;
    }
    defaults.axes.retain(|key, value| security(key) || offered(key, value));
    defaults
}

pub(crate) fn fill_defaults(config: &mut SessionConfig, defaults: SessionConfig, protocol_explicit: bool) {
    if !protocol_explicit {
        config.protocol = defaults.protocol;
    }
    if config.model.is_none() {
        config.model = defaults.model;
    }
    if config.mode.is_none() {
        config.mode = defaults.mode;
    }
    for (axis, value) in defaults.axes {
        config.axes.entry(axis).or_insert(value);
    }
}

/// Why a start or resume the hub never sent fails: the host went away, or
/// its connection no longer takes the servers the decision read (a
/// reconnect in between; api-8e-8f A2), or never took the hook sets.
fn not_sent_reason(err: &RequestError) -> &'static str {
    match err {
        RequestError::McpSourceUnsupported => crate::mcp_source::UNSUPPORTED,
        RequestError::McpUndeliverable => MCP_UNDELIVERABLE,
        RequestError::HookSetsUnsupported => HOOK_SETS_UNSUPPORTED,
        _ => "host_offline",
    }
}

/// A start the hub never sent: failed with `not_sent_reason`, its token
/// revoked (`Store::mark_failed`).
fn start_not_sent(state: &AppState, session_id: &str, err: RequestError) -> Response {
    if let Err(e) = state.store.mark_failed(session_id, not_sent_reason(&err)) {
        return internal(e);
    }
    request_failed(err)
}

/// A resume the hub never sent, as for a start, if it is still `starting`.
fn resume_not_sent(state: &AppState, session_id: &str, err: RequestError) -> Response {
    if let Err(e) = state.store.mark_failed_if_starting(session_id, not_sent_reason(&err)) {
        return internal(e);
    }
    resume_failed(err)
}

/// The code a start or resume the hub refused for its MCP servers fails
/// with (plan 8c's `mcp_isolation_unavailable`).
const MCP_UNDELIVERABLE: &str = "mcp_isolation_unavailable";

/// The code a start or resume the hub refused for its hook sets fails with
/// (skills spec §8).
pub(crate) const HOOK_SETS_UNSUPPORTED: &str = "hook_sets_unsupported";

/// The hook sets assigned to `host_id`, as a start, resume or delegated
/// attach carries them (skills spec §8); `None` when none are assigned.
pub(crate) fn hook_delivery(state: &AppState, host_id: &str) -> anyhow::Result<Option<HookDelivery>> {
    let sets = state.hosts.hook_sets_for_host(host_id)?;
    Ok((!sets.is_empty()).then_some(HookDelivery { sets }))
}

/// What the delivery decision reads of `host_id` outside the store (lane
/// L2): its live connection's capability and `agent`'s isolation, from the
/// hub, and whether its rules name another hat, from the kernel. A host not
/// connected takes nothing.
pub(crate) fn mcp_context(state: &AppState, host_id: &str, agent: &str) -> anyhow::Result<McpContext> {
    let Some((capable, isolation)) = state.hub.mcp_isolation(host_id, agent) else {
        return Ok(McpContext::NONE);
    };
    Ok(McpContext {
        source_policy: state
            .hub
            .has_capability(host_id, hennery_proto::frames::Capability::McpSourcePolicy),
        native_sources: state
            .hub
            .has_capability(host_id, hennery_proto::frames::Capability::McpNativeSources),
        capable,
        isolation,
        rules_name_other_hats: state.hosts.rules_name_other_hats(host_id)?,
    })
}

/// The longest search the list takes, in characters (plan 6b decision 8).
const SEARCH_MAX_CHARS: usize = 200;

/// `GET /api/sessions`' query (ACP core §9), and the view's summaries'
/// (plan 4a-ii). Every value is read as text, so a malformed one gets an
/// `ApiError`.
#[derive(Deserialize)]
pub(crate) struct ListParams {
    cursor: Option<String>,
    limit: Option<String>,
    q: Option<String>,
    hat: Option<String>,
    lifecycle: Option<String>,
}

/// A list query's value that cannot be honoured: 400 with this code and
/// message.
pub(crate) struct Refused(&'static str, String);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        error(StatusCode::BAD_REQUEST, self.0, self.1)
    }
}

/// An empty hat names none: refused, so that "no hat chosen" sent as
/// `hat=` is not answered with an empty list, or a count of none (6b: a
/// filter it cannot honour is refused, never ignored). The session list's
/// rule, and the list stream's.
pub(crate) fn refuse_empty_hat(hat: Option<&str>) -> Result<(), Refused> {
    if hat == Some("") {
        return Err(Refused("invalid", "hat names no hat".into()));
    }
    Ok(())
}

/// A list's query, checked: what a `ListQuery` borrows.
pub(crate) struct ListFilter<'a> {
    cursor: Option<Cursor>,
    limit: u32,
    lifecycles: Vec<&'a str>,
    search: Option<&'a str>,
    hat: Option<&'a str>,
}

impl<'a> ListFilter<'a> {
    /// The session list's filters (ACP core §9; plan 6b decision 8): pages
    /// of `limit` (50 by default, clamped to 1..=200) after `cursor`; only
    /// the comma-separated `lifecycle`s, unless `q` searches the title,
    /// cwd, branch and id of every session; and only the sessions of
    /// `hat`, with or without `q` (frontend §5; plan 5c). The hat is
    /// matched as given.
    pub(crate) fn parse(params: &'a ListParams) -> Result<Self, Refused> {
        let limit = match params.limit.as_deref().map(str::parse::<u32>) {
            None => LIST_DEFAULT_LIMIT,
            Some(Ok(limit)) => limit.clamp(1, LIST_MAX_LIMIT),
            Some(Err(_)) => return Err(Refused("invalid", "limit must be a whole number".into())),
        };
        let cursor = match params.cursor.as_deref().map(Cursor::decode) {
            None => None,
            Some(Some(cursor)) => Some(cursor),
            Some(None) => {
                return Err(Refused("invalid_cursor", "not a cursor this list gave out".into()));
            }
        };
        let search = params.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
        // A control character would cut the pattern short (a NUL ends it:
        // the second review's P4).
        if search.is_some_and(|q| q.chars().count() > SEARCH_MAX_CHARS || q.chars().any(char::is_control)) {
            return Err(Refused(
                "invalid",
                format!("a search is at most {SEARCH_MAX_CHARS} characters, with no control characters"),
            ));
        }
        let mut lifecycles: Vec<&str> = Vec::new();
        for name in params
            .lifecycle
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
        {
            if name.is_empty() || lifecycles.contains(&name) {
                continue;
            }
            if !LIFECYCLES.contains(&name) {
                return Err(Refused(
                    "invalid",
                    format!("lifecycle is a list of {}", LIFECYCLES.join(", ")),
                ));
            }
            lifecycles.push(name);
        }
        refuse_empty_hat(params.hat.as_deref())?;
        Ok(Self {
            cursor,
            limit,
            lifecycles,
            search,
            hat: params.hat.as_deref(),
        })
    }

    /// The hat the list is within, if one is named.
    pub(crate) fn hat(&self) -> Option<&'a str> {
        self.hat
    }

    pub(crate) fn query(&self) -> ListQuery<'_> {
        ListQuery {
            after: self.cursor.as_ref(),
            limit: self.limit,
            lifecycles: (!self.lifecycles.is_empty()).then_some(self.lifecycles.as_slice()),
            search: self.search,
            hat: self.hat,
        }
    }
}

/// The session list (ACP core §9; plan 6b decision 8): newest
/// `last_event_at` first, filtered and paged as `ListFilter` reads.
async fn list_sessions(State(state): State<AppState>, Query(params): Query<ListParams>) -> Response {
    let filter = match ListFilter::parse(&params) {
        Ok(filter) => filter,
        Err(refused) => return refused.into_response(),
    };
    match state.store.list(&filter.query()) {
        Ok(page) => Json(page).into_response(),
        Err(err) => internal(err),
    }
}

/// Session detail (ACP core §9): the list item, as stored, plus the open
/// turn and the open questions.
async fn session_detail(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let (session, item) = match (state.store.find_session(&id), state.store.find_session_item(&id)) {
        (Ok(Some(s)), Ok(Some(item))) => (s, item),
        (Ok(None), _) | (_, Ok(None)) => return missing_session(&state, &id),
        (Err(err), _) | (_, Err(err)) => return internal(err),
    };
    let open_turn = match session.open_turn_id {
        Some(turn_id) => match state.store.turn_state(&turn_id) {
            Ok(Some(turn_state)) => Some(OpenTurn {
                turn_id,
                state: turn_state,
            }),
            Ok(None) => None,
            Err(err) => return internal(err),
        },
        None => None,
    };
    let pending = match state.store.open_pending(&id) {
        Ok(pending) => pending,
        Err(err) => return internal(err),
    };
    let mcp_delivery = match state.store.mcp_delivery(&id) {
        Ok(delivery) => delivery,
        Err(err) => return internal(err),
    };
    let mcp_source_policy = match state.store.mcp_source_state(&id) {
        Ok(policy) => policy,
        Err(err) => return internal(err),
    };
    let hook_sets = match state.store.hook_sets_applied(&id) {
        Ok(applied) => applied,
        Err(err) => return internal(err),
    };
    Json(SessionDetail {
        agent_session_id: session.agent_session_id,
        mcp_source_policy,
        configuration_error: session.configuration_error,
        session: item,
        open_turn,
        pending,
        mcp_delivery,
        hook_sets,
    })
    .into_response()
}

/// A session that is not here (redesign 2026-12 §11.5): 410 `deleted` for
/// a tombstone, which `GET …/leftovers` says more about, else 404
/// `not_found` for an id that never was a session here.
pub(crate) fn missing_session(state: &AppState, id: &str) -> Response {
    match state.store.is_tombstone(id) {
        Ok(true) => error(StatusCode::GONE, "deleted", "this session was deleted"),
        Ok(false) => error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => internal(err),
    }
}

/// `GET /api/sessions/{id}/leftovers` (redesign 2026-12 §11.5): what a
/// delete left of tombstone `id`: the agent's transcript on its host, as
/// far as it is removed, and the managed worktree it worked in, while
/// that is kept. 404 for an id that is no tombstone.
async fn session_leftovers(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.is_tombstone(&id) {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    let host_transcript = match state.store.forget_records_of(&id) {
        Ok(records) => records.into_iter().map(crate::forget::listed).collect(),
        Err(err) => return internal(err),
    };
    let workspace = match state.store.tombstone_workspace(&id) {
        Ok(workspace) => workspace,
        Err(err) => return internal(err),
    };
    Json(SessionLeftovers {
        host_transcript,
        workspace,
    })
    .into_response()
}

/// 409 `hat_purging` (plan 9c decision 10c): the hat is frozen for its
/// purge, so nothing starts, resumes or moves in or out of it.
pub(crate) fn hat_purging(state: &AppState, hat_id: &str) -> Response {
    error(
        StatusCode::CONFLICT,
        "hat_purging",
        format!("{} is being purged", hat_name(state, hat_id)),
    )
}

/// 409 `hat_not_allowed`: the hat's host list leaves `host_id` out.
pub(crate) fn hat_not_allowed(state: &AppState, hat_id: &str, host_id: &str) -> Response {
    let host = match state.hosts.host(host_id) {
        Ok(Some(host)) => host.name,
        _ => host_id.to_string(),
    };
    error(
        StatusCode::CONFLICT,
        "hat_not_allowed",
        format!(
            "{} may not be used on {host}: add the host in the hat's settings, or use another hat",
            hat_name(state, hat_id)
        ),
    )
}

/// `hat_id` for a message: by its name, by its id when it has none, or "no
/// hat" for a session from before hats that got none.
fn hat_name(state: &AppState, hat_id: &str) -> String {
    if hat_id.is_empty() {
        return "no hat".to_string();
    }
    match state.hosts.hat(hat_id) {
        Ok(Some(hat)) => format!("hat {:?}", hat.name),
        _ => format!("hat {hat_id}"),
    }
}

/// `PATCH /api/sessions/{id}` (ACP core §9): re-assign the session to another
/// hat (ACP core §4.9), 200 with its detail. Only with no running adapter,
/// and only from a session stepped up within five minutes (plan 5d decision
/// 2): it moves the session's history into another hat's reach.
async fn update_session(
    State(state): State<AppState>,
    Extension(operator_session): Extension<Authenticated>,
    Path(id): Path<String>,
    ApiJson(req): ApiJson<UpdateSessionRequest>,
) -> Response {
    if req.title.as_ref().and_then(|t| t.as_ref()).is_some_and(|t| {
        crate::store::one_line(
            t,
            hennery_proto::rest::TITLE_MAX_CHARS,
            hennery_proto::rest::TITLE_MAX_JSON_BYTES,
        )
        .is_none()
    }) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid",
            "title must contain visible text; use null to reset it",
        );
    }
    if let Some(hat_id) = req.hat_id {
        if !operator_session.stepped_up(unix_now()) {
            return hennery_kernel::auth::step_up_required();
        }
        match state.store.reassign_hat(&id, &hat_id) {
            Ok(Reassign::Done(event)) => {
                tracing::info!(session_id = %id, %hat_id, "session re-assigned");
                state.hub.publish(event);
            }
            Ok(Reassign::Unchanged) => {}
            Ok(Reassign::PluginExposure) => {
                return error(
                    StatusCode::CONFLICT,
                    "plugin_exposure",
                    "start a clean session to change hats after plug-in exposure",
                );
            }
            Ok(Reassign::Attached(lifecycle)) => {
                return error(
                    StatusCode::CONFLICT,
                    &lifecycle,
                    match lifecycle.as_str() {
                        "presumed_parked" => {
                            "its host has been away and may still run it: close the session first".to_string()
                        }
                        other => format!("the session is {other}: park or close it first"),
                    },
                );
            }
            Ok(Reassign::UnknownHat) => return error(StatusCode::BAD_REQUEST, "invalid", "no such hat"),
            Ok(Reassign::HatNotAllowed(host)) => return hat_not_allowed(&state, &hat_id, &host),
            Ok(Reassign::HatPurging) => {
                return error(
                    StatusCode::CONFLICT,
                    "hat_purging",
                    "the session's hat or the one it would move to is being purged",
                );
            }
            Ok(Reassign::NotFound) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
            Err(err) => return internal(err),
        }
    }
    if let Some(pinned) = req.sidebar_pinned {
        match state.store.set_sidebar_pin(&id, pinned) {
            Ok(Some(event)) => state.hub.publish(event),
            Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
            Err(err) => return internal(err),
        }
    }
    if let Some(title) = req.title {
        match state.store.rename_session(&id, title.as_deref()) {
            Ok(Some(event)) => state.hub.publish(event),
            Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
            Err(err) => return internal(err),
        }
    }
    session_detail(State(state), Path(id)).await
}

/// Resume a parked, closed or failed session (ACP core §4.3): 202 with the
/// lifecycle once the host's `session_started` is ingested. Its cwd is
/// resolved on its host again first, and must still be the same directory
/// (409 `cwd_moved`, plan 5c decision 4), and its hat re-resolved: a
/// different one refuses the resume (409 `hat_mismatch`) until the session
/// is re-assigned.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResumeOptions {
    #[serde(default)]
    protocol: Option<hennery_proto::frames::AcpProtocolPreference>,
}

async fn resume(State(state): State<AppState>, Path(id): Path<String>, request: axum::extract::Request) -> Response {
    use axum::extract::FromRequest;
    let (parts, body) = request.into_parts();
    let bytes = match tokio::time::timeout(Duration::from_secs(30), axum::body::to_bytes(body, 1024)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "the request body is too large",
            );
        }
        Err(_) => {
            let mut response = error(
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "request body deadline exceeded",
            );
            response
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
            return response;
        }
    };
    let options = if bytes.is_empty() {
        ResumeOptions::default()
    } else {
        let request = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
        match ApiJson::<ResumeOptions>::from_request(request, &state).await {
            Ok(ApiJson(options)) => options,
            Err(rejection) => return rejection.into_response(),
        }
    };
    resume_with_protocol(state, id, None, options.protocol).await
}
pub(crate) async fn resume_authorized(
    state: AppState,
    id: String,
    external: Option<crate::external_control::Command>,
) -> Response {
    resume_with_protocol(state, id, external, None).await
}

async fn resume_with_protocol(
    state: AppState,
    id: String,
    external: Option<crate::external_control::Command>,
    protocol: Option<hennery_proto::frames::AcpProtocolPreference>,
) -> Response {
    let session = match state.store.find_session(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    };
    if !session.config.cache_retention.is_inherit()
        && !state.hub.has_capability(&session.host_id, Capability::CacheRetention)
    {
        return error(
            StatusCode::CONFLICT,
            "cache_retention_unavailable",
            "this host does not support the requested cache retention",
        );
    }
    let busy = |lifecycle: &str| {
        error(
            StatusCode::CONFLICT,
            lifecycle,
            format!("the session is already {lifecycle}"),
        )
    };
    if matches!(session.lifecycle.as_str(), "starting" | "active") {
        return busy(&session.lifecycle);
    }
    // Checked before any state changes, so an offline host leaves the
    // session exactly as it was.
    if !state.hub.is_ready(&session.host_id) {
        return request_failed(RequestError::NotConnected);
    }
    // Before the host is asked anything (ACP core §4.3).
    if session.agent_session_id.is_none() {
        return no_record();
    }
    let on_host = match session_cwd(&state, &session.host_id, &session.cwd).await {
        Ok(on_host) => on_host,
        Err(why) => return why.into_response(),
    };
    if on_host.canonical != session.cwd {
        return error(
            StatusCode::CONFLICT,
            "cwd_moved",
            format!(
                "the session's directory {:?} now resolves to {:?} on its host; start a new session there",
                session.cwd, on_host.canonical
            ),
        );
    }
    let hat = match session_hat(&state, &session.host_id, &session.cwd) {
        Ok(hat) => hat,
        Err(why) => return why.into_response(),
    };
    let mcp_context = match mcp_context(&state, &session.host_id, &session.agent) {
        Ok(context) => context,
        Err(err) => return internal(err),
    };
    let hooks = match hook_delivery(&state, &session.host_id) {
        Ok(hooks) => hooks,
        Err(err) => return internal(err),
    };
    let (agent_session_id, committed_seq, config, mcp) = match state.store.request_resume_authorized_with_protocol(
        &id,
        &hat.hat_id,
        mcp_context,
        external.as_ref(),
        protocol,
    ) {
        Ok(ResumeRequest::Starting {
            events,
            agent_session_id,
            committed_seq,
            config,
            mcp,
        }) => {
            for event in events {
                state.hub.publish(event);
            }
            (agent_session_id, committed_seq, config, mcp)
        }
        // A concurrent resume got there first (ACP core §12 scenario 11).
        Ok(ResumeRequest::Busy(lifecycle)) if lifecycle == "presumed_parked" => {
            return error(
                StatusCode::CONFLICT,
                "presumed_parked",
                "the host may still run this process; reconcile or close it before a new attach",
            );
        }
        Ok(ResumeRequest::Busy(lifecycle)) => return busy(&lifecycle),
        Ok(ResumeRequest::NoRecord) => return no_record(),
        Ok(ResumeRequest::HatMismatch(stored)) => {
            return error(
                StatusCode::CONFLICT,
                "hat_mismatch",
                format!(
                    "the session belongs to {}, but its directory now resolves to {}; re-assign the session, or change the path rules",
                    hat_name(&state, &stored),
                    hat_name(&state, &hat.hat_id)
                ),
            );
        }
        Ok(ResumeRequest::HatNotAllowed) => return hat_not_allowed(&state, &session.hat_id, &session.host_id),
        Ok(ResumeRequest::HatPurging) => return hat_purging(&state, &session.hat_id),
        Ok(ResumeRequest::NotFound) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) if err.is::<crate::mcp_source::Unsupported>() => {
            return error(
                StatusCode::CONFLICT,
                crate::mcp_source::UNSUPPORTED,
                "this host/profile cannot honor the hat's MCP source policy",
            );
        }
        Err(err) => return internal(err),
    };
    let request_id = mcp.request_id();
    let frame = CollectorFrame::ResumeSession {
        request_id: request_id.clone(),
        session_id: id.clone(),
        committed_seq,
        agent: session.agent,
        cwd: session.cwd,
        agent_session_id,
        // Re-applied after the load (ACP core §4.3).
        config,
        // The hat the resume just re-resolved, equal to the stored one, and
        // what it was given, with a fresh token (plan 8e).
        hat_id: hat.hat_id.clone(),
        mcp: mcp.frame(),
        hooks,
    };
    let undo = Undo::Start { session_id: id.clone() };
    match crate::external_control::guarded_request(
        &state,
        external.as_ref(),
        "resume",
        &request_id,
        state
            .hub
            .request_with_undo(&session.host_id, &request_id, frame, START_TIMEOUT, undo),
    )
    .await
    {
        Ok(_) => lifecycle_response(&state, &id),
        // Still `starting`: the next handshake reconciles it (ACP core §3.4).
        Err(RequestError::DeliveryUnknown) => request_failed(RequestError::DeliveryUnknown),
        // Never sent: the host went away since the check above, or no
        // longer takes the servers or the hook sets.
        Err(
            err @ (RequestError::NotConnected
            | RequestError::McpUndeliverable
            | RequestError::McpSourceUnsupported
            | RequestError::HookSetsUnsupported),
        ) => {
            // A client's continuation waits for a host that went away.
            if let (RequestError::NotConnected, Some(command)) = (&err, external.as_ref()) {
                match state.store.unsent_continuation_resume(command) {
                    Ok(true) => return resume_failed(err),
                    Ok(false) => {}
                    Err(err) => return internal(err),
                }
            }
            resume_not_sent(&state, &id, err)
        }
        // The socket task has already failed the session with the host's
        // code (`Undo::Start`).
        Err(err) => resume_failed(err),
    }
}

/// Send a prompt (ACP core §4.4, §9). Everything that can refuse it is
/// checked before anything is written (plan 6a): the content, the session,
/// and for images the host's `images` capability. Its images are then
/// saved, and the turn opened with references to them; only the frame to
/// the host carries their bytes, in the blocks as checked (the review's
/// A1).
async fn prompt(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ApiJson(req): ApiJson<PromptRequest>,
) -> Response {
    prompt_authorized(state, id, req, None).await
}
pub(crate) async fn prompt_authorized(
    state: AppState,
    id: String,
    req: PromptRequest,
    mut external: Option<crate::external_control::Command>,
) -> Response {
    let mut checked = match content::check(req.content) {
        Ok(checked) => checked,
        Err(Refusal::Empty) => {
            return error(
                StatusCode::BAD_REQUEST,
                "empty_prompt",
                "a prompt needs text or an image",
            );
        }
        Err(Refusal::Invalid(why)) => return error(StatusCode::BAD_REQUEST, "invalid_content", why),
        Err(Refusal::TooLarge(why)) => return error(StatusCode::PAYLOAD_TOO_LARGE, "content_too_large", why),
    };
    let key = match req
        .request_key
        .as_deref()
        .map(|key| PromptRequestKey::new(key, &checked))
        .transpose()
    {
        Ok(key) => key,
        Err(err) => return queue_error(err),
    };
    if let Some(key) = key.as_ref() {
        match state.store.prompt_receipt(&id, key) {
            Ok(Some(receipt)) => return accepted_prompt_receipt(receipt),
            Ok(None) => {}
            Err(err) => return queue_error(err),
        }
    }
    let session = match state.store.find_session(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    };
    match state.hosts.is_revoked(&session.host_id) {
        Ok(true) => return queue_error(anyhow::anyhow!("host_revoked")),
        Ok(false) => {}
        Err(err) => return internal(err),
    }
    if !matches!(session.lifecycle.as_str(), "active" | "parked") {
        return error(StatusCode::CONFLICT, "not_attached", "resume the session first");
    }
    if let Some(reason) = session.configuration_error {
        return error(StatusCode::CONFLICT, "configuration_mismatch", reason);
    }
    if session.lifecycle == "parked" && !state.hub.has_connection(&session.host_id) {
        return request_failed(RequestError::NotConnected);
    }
    if !checked.images.is_empty() {
        // A host that is gone has no capabilities: it is offline, not one
        // without images.
        if !state.hub.is_ready(&session.host_id) {
            return request_failed(RequestError::NotConnected);
        }
        // Never an image to a host that did not announce it (ACP core §3.3).
        let files_supported = state.hub.has_capability(&session.host_id, Capability::Files);
        if !files_supported
            && checked
                .stored
                .iter()
                .any(|b| matches!(b, hennery_proto::rest::StoredBlock::File { .. }))
        {
            return error(
                StatusCode::CONFLICT,
                "files_unsupported",
                "file attachments require an updated host",
            );
        }
        let images_supported = !checked
            .stored
            .iter()
            .any(|b| matches!(b, hennery_proto::rest::StoredBlock::Image { .. }))
            || state.hub.has_capability(&session.host_id, Capability::Images);
        if !images_supported {
            return error(
                StatusCode::CONFLICT,
                "images_unsupported",
                "this host cannot take images; send text only",
            );
        }
    }
    match state.store.prompt_must_queue(&id) {
        Ok(true) => return external_queue_or_operator(&state, &id, &checked, key.as_ref(), external.as_ref()),
        Ok(false) => {}
        Err(err) => return internal(err),
    }
    if let Err(err) = state.store.save_images(&checked.images) {
        return internal(err);
    }
    let turn_id = external
        .as_ref()
        .and_then(|c| c.turn_id.clone())
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    if let Some(command) = external.as_mut() {
        command.turn_id = Some(turn_id.clone());
    }
    let Some(_admission) = state.store.reserve_prompt(&id) else {
        return external_queue_or_operator(&state, &id, &checked, key.as_ref(), external.as_ref());
    };
    let request_id = uuid::Uuid::now_v7().to_string();
    let mut startup = state
        .store
        .mcp()
        .startup_context(
            &id,
            &request_id,
            state.hub.has_capability(&session.host_id, Capability::PluginContext),
        )
        .await;
    match state
        .store
        .open_prompt_authorized(&id, &turn_id, &checked, &mut startup, key.as_ref(), external.as_ref())
    {
        Ok(PromptAdmission::Opened) => {}
        Ok(PromptAdmission::MustQueue) => {
            return external_queue_or_operator(&state, &id, &checked, key.as_ref(), external.as_ref());
        }
        Ok(PromptAdmission::Existing(receipt)) => return accepted_prompt_receipt(receipt),
        Err(err) => return queue_error(err),
    }
    drop(_admission);
    let frame = CollectorFrame::Prompt {
        plugin_context: startup.and_then(|record| record.block),
        request_id: request_id.clone(),
        session_id: id.clone(),
        turn_id: turn_id.clone(),
        content: std::mem::take(&mut checked.sent),
    };
    let undo = Undo::Prompt {
        session_id: id.clone(),
        turn_id: turn_id.clone(),
    };
    match crate::external_control::guarded_request(
        &state,
        external.as_ref(),
        "prompt",
        &request_id,
        state
            .hub
            .request_with_undo(&session.host_id, &request_id, frame, PROMPT_TIMEOUT, undo),
    )
    .await
    {
        Ok(_) => (StatusCode::ACCEPTED, Json(PromptResponse { turn_id })).into_response(),
        // Unknown delivery keeps the turn open; the outbox resolves it.
        Err(RequestError::DeliveryUnknown) => request_failed(RequestError::DeliveryUnknown),
        // Never sent.
        Err(RequestError::NotConnected) => {
            if let Err(e) = state.store.abandon_turn(&id, &turn_id) {
                return internal(e);
            }
            request_failed(RequestError::NotConnected)
        }
        // The socket task has already removed the turn (`Undo::Prompt`).
        Err(err) => request_failed(err),
    }
}

fn external_queue_or_operator(
    state: &AppState,
    id: &str,
    checked: &content::Checked,
    key: Option<&PromptRequestKey>,
    external: Option<&crate::external_control::Command>,
) -> Response {
    if external.is_some() {
        (StatusCode::ACCEPTED, Json(serde_json::json!({"external_queued":true}))).into_response()
    } else {
        accept_queued_prompt(state, id, checked, key)
    }
}
fn queue_error(err: anyhow::Error) -> Response {
    match err.to_string().as_str() {
        "host_revoked" => error(
            StatusCode::CONFLICT,
            "host_revoked",
            crate::prompt_queue::failure_reason("host_revoked"),
        ),
        "steering_unsupported" => error(
            StatusCode::CONFLICT,
            "steering_unsupported",
            "The attached adapter does not support steering.",
        ),
        "steering_unavailable" => error(
            StatusCode::CONFLICT,
            "steering_unavailable",
            "Steering needs an attached session with a running turn.",
        ),
        "host_offline" => error(StatusCode::CONFLICT, "host_offline", "The host is offline."),
        "invalid_request_key" => error(
            StatusCode::BAD_REQUEST,
            "invalid_request_key",
            "A request key must contain 1 to 128 printable ASCII characters.",
        ),
        "request_key_conflict" => error(
            StatusCode::CONFLICT,
            "request_key_conflict",
            "This request key was already used for a different message. Submit the changed message with a new key.",
        ),
        "queue_full" => error(
            StatusCode::CONFLICT,
            "queue_full",
            "The queue is full (32 messages or 1 MiB including images). Remove an item or wait for delivery.",
        ),
        "continuation_unavailable" => error(
            StatusCode::CONFLICT,
            "continuation_unavailable",
            "The time has passed or the session has changed. Check the latest turn and queue.",
        ),
        "queue_unavailable" => error(
            StatusCode::CONFLICT,
            "queue_unavailable",
            "The session cannot accept queued messages. Review its status before sending again.",
        ),
        "queue_item_unavailable" => error(
            StatusCode::CONFLICT,
            "queue_item_unavailable",
            "This message is already being delivered or was removed. Refresh the queue.",
        ),
        "queue_retry_unavailable" => error(
            StatusCode::CONFLICT,
            "queue_retry_unavailable",
            "This message cannot be retried from the queue. Refresh the queue before taking further action.",
        ),
        "queue_retry_session_unavailable" => error(
            StatusCode::CONFLICT,
            "queue_retry_session_unavailable",
            "Resume the session and resolve any settings error before retrying this message.",
        ),
        "empty_prompt" => error(
            StatusCode::BAD_REQUEST,
            "empty_prompt",
            "Write some text or keep an image.",
        ),
        "content_too_large" => error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "content_too_large",
            "A prompt's text takes at most 2 MiB.",
        ),
        _ => internal(err),
    }
}
fn accepted_prompt_receipt(receipt: PromptReceipt) -> Response {
    (StatusCode::ACCEPTED, Json(receipt)).into_response()
}

fn accept_queued_prompt(
    state: &AppState,
    id: &str,
    checked: &content::Checked,
    key: Option<&PromptRequestKey>,
) -> Response {
    match state.store.admit_operator_followup(id, checked, key, Some(&state.hub)) {
        Ok(receipt) => {
            if let Err(err) = state.store.flush_prompt_queue_changes(&state.hub) {
                // Acceptance already committed. The durable dirty flag lets
                // the worker repair publication without another operator send.
                tracing::warn!(session_id = id, error = %err, "queued prompt notification deferred");
            }
            accepted_prompt_receipt(receipt)
        }
        Err(err) => queue_error(err),
    }
}
#[derive(Deserialize, serde::Serialize)]
struct AutoContinue {
    enabled: bool,
}

async fn auto_continue(State(state): State<AppState>, Path(hat): Path<String>) -> Response {
    auto_continue_setting(&state, &hat, None)
}

async fn set_auto_continue(
    State(state): State<AppState>,
    Path(hat): Path<String>,
    ApiJson(request): ApiJson<AutoContinue>,
) -> Response {
    auto_continue_setting(&state, &hat, Some(request.enabled))
}

fn auto_continue_setting(state: &AppState, hat: &str, change: Option<bool>) -> Response {
    match state.store.hat_auto_continue(hat, change) {
        Ok(Some(enabled)) => (
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(AutoContinue { enabled }),
        )
            .into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "No such hat."),
        Err(err) => internal(err),
    }
}

async fn scheduled_turns_setting(State(state): State<AppState>, Path(hat): Path<String>) -> Response {
    hat_scheduled_turns(&state, &hat, None)
}

async fn set_scheduled_turns_setting(
    State(state): State<AppState>,
    Path(hat): Path<String>,
    ApiJson(request): ApiJson<AutoContinue>,
) -> Response {
    hat_scheduled_turns(&state, &hat, Some(request.enabled))
}

fn hat_scheduled_turns(state: &AppState, hat: &str, change: Option<bool>) -> Response {
    match state.store.hat_scheduled_turns(hat, change) {
        Ok(Some(enabled)) => {
            if change.is_some()
                && let Err(err) = state.store.flush_prompt_queue_changes(&state.hub)
            {
                tracing::warn!(error = %err, "scheduled turn notification deferred");
            }
            (
                [(header::CACHE_CONTROL, "private, no-store")],
                Json(AutoContinue { enabled }),
            )
                .into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "No such hat."),
        Err(err) => internal(err),
    }
}

/// What waits in the session, after `change` when there is one.
fn scheduled_turns_after(state: &AppState, id: &str, change: impl FnOnce() -> anyhow::Result<()>) -> Response {
    match state.store.find_session(id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    if let Err(err) = change() {
        return match err.to_string().as_str() {
            "scheduled_turn_gone" => error(
                StatusCode::CONFLICT,
                "scheduled_turn_gone",
                "This turn has started or was cancelled.",
            ),
            "schedule_time" => error(
                StatusCode::BAD_REQUEST,
                "schedule_time",
                "Choose a time in the future, at most 30 days ahead.",
            ),
            "schedule_text" => error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "schedule_text",
                "A scheduled turn takes at most 16 KiB of text.",
            ),
            "empty_prompt" => error(StatusCode::BAD_REQUEST, "empty_prompt", "Write some text."),
            _ => internal(err),
        };
    }
    if let Err(err) = state.store.flush_prompt_queue_changes(&state.hub) {
        tracing::warn!(session_id = id, error = %err, "scheduled turn notification deferred");
    }
    match state.store.scheduled_turns(id) {
        Ok(turns) => Json(turns).into_response(),
        Err(err) => internal(err),
    }
}

async fn scheduled_turns(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    scheduled_turns_after(&state, &id, || Ok(()))
}

async fn edit_scheduled_turn(
    State(state): State<AppState>,
    Path((id, turn)): Path<(String, String)>,
    ApiJson(req): ApiJson<hennery_proto::rest::EditScheduledTurn>,
) -> Response {
    scheduled_turns_after(&state, &id, || {
        state
            .store
            .edit_scheduled_turn(&id, &turn, req.at, &req.text, crate::scheduled_turns::now_ms())
    })
}

async fn run_scheduled_turn(State(state): State<AppState>, Path((id, turn)): Path<(String, String)>) -> Response {
    scheduled_turns_after(&state, &id, || {
        state
            .store
            .run_scheduled_turn(&id, &turn, crate::scheduled_turns::now_ms())
    })
}

async fn cancel_scheduled_turn(State(state): State<AppState>, Path((id, turn)): Path<(String, String)>) -> Response {
    scheduled_turns_after(&state, &id, || state.store.cancel_scheduled_turn(&id, &turn))
}

#[derive(Deserialize)]
struct ContinueAt {
    event_id: i64,
    at_ms: i64,
}

async fn continue_at(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<ContinueAt>,
) -> Response {
    let Some(_admission) = state.store.reserve_prompt(&id) else {
        return error(StatusCode::CONFLICT, "busy", "Another prompt is being sent.");
    };
    match state.store.schedule_continuation(&id, request.event_id, request.at_ms) {
        Ok(()) => {
            if let Err(err) = state.store.flush_prompt_queue_changes(&state.hub) {
                tracing::warn!(session_id = id, error = %err, "queued prompt notification deferred");
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => queue_error(err),
    }
}

async fn prompt_queue(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.find_session(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    match state.store.operator_prompt_queue(&id) {
        Ok(queue) => Json(queue).into_response(),
        Err(err) => internal(err),
    }
}
async fn steer_queued_prompt(State(state): State<AppState>, Path((id, queue_id)): Path<(String, String)>) -> Response {
    match state.store.find_session(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    if let Err(err) = state.store.steer_operator_prompt(&id, &queue_id, &state.hub) {
        return queue_error(err);
    }
    if let Err(err) = state.store.flush_prompt_queue_changes(&state.hub) {
        tracing::warn!(session_id=id, error=%err, "steering notification deferred");
    }
    prompt_queue(State(state), Path(id)).await
}

async fn retry_queued_prompt(State(state): State<AppState>, Path((id, queue_id)): Path<(String, String)>) -> Response {
    match state.store.find_session(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    if let Err(err) = state.store.retry_operator_prompt(&id, &queue_id, &state.hub) {
        return queue_error(err);
    }
    if let Err(err) = state.store.flush_prompt_queue_changes(&state.hub) {
        tracing::warn!(session_id=id, error=%err, "queue retry notification deferred");
    }
    prompt_queue(State(state), Path(id)).await
}

async fn edit_queued_prompt(
    State(state): State<AppState>,
    Path((id, queue_id)): Path<(String, String)>,
    ApiJson(req): ApiJson<hennery_proto::rest::EditQueuedPrompt>,
) -> Response {
    match state.store.find_session(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    if let Err(err) = state.store.edit_operator_prompt(&id, &queue_id, &req.text) {
        return queue_error(err);
    }
    if let Err(err) = state.store.flush_prompt_queue_changes(&state.hub) {
        tracing::warn!(session_id = id, error = %err, "queued prompt edit notification deferred");
    }
    prompt_queue(State(state), Path(id)).await
}
async fn remove_queued_prompt(State(state): State<AppState>, Path((id, queue_id)): Path<(String, String)>) -> Response {
    match state.store.find_session(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    match state.store.remove_operator_prompt(&id, &queue_id) {
        Ok(true) => {}
        Ok(false) => {
            return error(
                StatusCode::CONFLICT,
                "queue_item_unavailable",
                "This message is already being delivered or was removed.",
            );
        }
        Err(err) => return internal(err),
    }
    if let Err(err) = state.store.flush_prompt_queue_changes(&state.hub) {
        tracing::warn!(session_id = id, error = %err, "queued prompt removal notification deferred");
    }
    prompt_queue(State(state), Path(id)).await
}

/// One of the owner's images (plan 6a), by its hash. Served as the type it
/// was stored as, never sniffed, and never as a document: no script, no
/// style, no frame. Its name is its hash, so it never changes: cached for a
/// year, privately, since it needs the cookie.
async fn attachment(State(state): State<AppState>, Path(sha256): Path<String>) -> Response {
    let found = match state.store.attachment(&sha256) {
        Ok(Some(found)) => found,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such attachment"),
        Err(err) => return internal(err),
    };
    let Ok(mime) = HeaderValue::from_str(&found.mime) else {
        return internal(anyhow::anyhow!("attachment {sha256} has a type no header can carry"));
    };
    let headers = [
        (header::CONTENT_TYPE, mime),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'"),
        ),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=31536000, immutable"),
        ),
        // The review's O8: no other site may embed it.
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        ),
    ];
    let mut response = (headers, found.bytes).into_response();
    // Generic bytes must never become an active same-origin document.
    if !content::IMAGE_TYPES.contains(&found.mime.as_str()) {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
    }
    response
}

/// The owner's attachment store, for Settings (ACP core §15, plan 6a).
async fn attachment_usage(State(state): State<AppState>) -> Response {
    match state.store.attachment_usage() {
        Ok(usage) => Json(usage).into_response(),
        Err(err) => internal(err),
    }
}

/// Cancel the open turn (ACP core §9): 202 `CancelResponse` once that
/// turn's `turn_ended` is ingested, with the outcome it really had: a turn
/// that finished before the cancel reached the agent is not `cancelled`.
/// That includes a turn whose end was ingested between reading the open
/// turn and sending the cancel: the host then answers `not_running`, and
/// the stored outcome is the answer.
async fn cancel(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    cancel_authorized(state, id, None).await
}
pub(crate) async fn cancel_authorized(
    state: AppState,
    id: String,
    external: Option<crate::external_control::Command>,
) -> Response {
    let session = match state.store.find_session(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    };
    if let Some(command) = external.as_ref()
        && command.turn_id.as_ref() != session.open_turn_id.as_ref()
        && let Some(turn) = command.turn_id.as_deref()
    {
        return match state.store.external_turn_outcome(command, turn) {
            Ok(Some(outcome)) => (
                StatusCode::ACCEPTED,
                Json(CancelResponse {
                    turn_id: turn.into(),
                    outcome,
                }),
            )
                .into_response(),
            Ok(None) => error(
                StatusCode::CONFLICT,
                "turn_changed",
                "the requested turn is no longer running",
            ),
            Err(e) => internal(e),
        };
    }
    if session.lifecycle != "active" || !state.hub.is_ready(&session.host_id) {
        return error(StatusCode::CONFLICT, "not_attached", "the session is not attached");
    }
    let Some(turn_id) = session.open_turn_id else {
        return error(StatusCode::CONFLICT, "no_open_turn", "no turn is in flight");
    };
    let request_id = uuid::Uuid::now_v7().to_string();
    let frame = CollectorFrame::CancelTurn {
        request_id: request_id.clone(),
        session_id: id.clone(),
        turn_id: turn_id.clone(),
    };
    match crate::external_control::guarded_request(
        &state,
        external.as_ref(),
        "cancel",
        &request_id,
        state
            .hub
            .request_for_turn(&session.host_id, &request_id, &id, &turn_id, frame, CANCEL_TIMEOUT),
    )
    .await
    {
        Ok(SessionBody::TurnEnded { turn_id, outcome, .. }) => {
            (StatusCode::ACCEPTED, Json(CancelResponse { turn_id, outcome })).into_response()
        }
        Ok(other) => internal(anyhow::anyhow!("cancel completed by {other:?}")),
        Err(RequestError::Rejected { code, message }) if code == "not_running" => {
            match state.store.ended_turn_outcome(&turn_id) {
                Ok(Some(outcome)) => (StatusCode::ACCEPTED, Json(CancelResponse { turn_id, outcome })).into_response(),
                // The host has no such turn in flight, and it has not ended.
                Ok(None) => request_failed(RequestError::Rejected { code, message }),
                Err(err) => internal(err),
            }
        }
        Err(err) => request_failed(err),
    }
}

/// The session's config catalogue and current values (ACP core §9).
async fn catalog(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    catalog_response(&state, &id, StatusCode::OK)
}

fn catalog_response(state: &AppState, id: &str, status: StatusCode) -> Response {
    match state.store.catalog(id) {
        Ok(Some(catalog)) => (status, Json(catalog)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => internal(err),
    }
}

/// Switch one config option of an attached session (ACP core §9): 202
/// with the session's catalogue once the host's `config_applied` is
/// ingested. Every viewer sees the change as SSE `catalog_changed`.
async fn set_config(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ApiJson(req): ApiJson<ConfigRequest>,
) -> Response {
    set_config_authorized(state, id, req, None).await
}
pub(crate) async fn set_config_authorized(
    state: AppState,
    id: String,
    req: ConfigRequest,
    external: Option<crate::external_control::Command>,
) -> Response {
    let session = match state.store.find_session(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    };
    if session.lifecycle != "active" || !state.hub.is_ready(&session.host_id) {
        return error(StatusCode::CONFLICT, "not_attached", "resume the session first");
    }
    let request_id = uuid::Uuid::now_v7().to_string();
    let frame = CollectorFrame::SetConfig {
        request_id: request_id.clone(),
        session_id: id.clone(),
        config_id: req.config_id,
        value: req.value,
    };
    match crate::external_control::guarded_request(
        &state,
        external.as_ref(),
        "config",
        &request_id,
        state.hub.request(&session.host_id, &request_id, frame, CONFIG_TIMEOUT),
    )
    .await
    {
        Ok(_) => catalog_response(&state, &id, StatusCode::ACCEPTED),
        Err(err) => request_failed(err),
    }
}

/// Answer a pending request (ACP core §4.6, §9): 202 once the answer is
/// queued durably, whatever the host's state. It goes out now if the host
/// is connected and reconciled, else after its next handshake; the verdict
/// follows as SSE `pending_changed`.
async fn answer(
    State(state): State<AppState>,
    Path((id, pending_id)): Path<(String, String)>,
    ApiJson(req): ApiJson<AnswerRequest>,
) -> Response {
    match state.store.submit_answer(&id, &pending_id, &req) {
        Ok(AnswerSubmission::Queued(queued)) => {
            let crate::store::QueuedAnswer {
                event,
                host_id,
                frame,
                request_id,
            } = *queued;
            state.hub.publish(event);
            match state.store.deliver_answer_if_current(&id, &pending_id, || {
                state.hub.notify(&host_id, frame);
            }) {
                Ok(true) => {}
                Ok(false) => {
                    return error(
                        StatusCode::CONFLICT,
                        "work_assignment_changed",
                        "The assignment changed before this answer was sent",
                    );
                }
                Err(e) => return internal(e),
            }
            let body = AnswerResponse { pending_id, request_id };
            (StatusCode::ACCEPTED, Json(body)).into_response()
        }
        Ok(AnswerSubmission::NotFound) => error(StatusCode::NOT_FOUND, "not_found", "no such pending request"),
        Ok(AnswerSubmission::NotOpen) => error(
            StatusCode::CONFLICT,
            "not_open",
            "the request was answered or cancelled already",
        ),
        Ok(AnswerSubmission::AlreadyAnswered) => error(
            StatusCode::CONFLICT,
            "already_answered",
            "an answer is already on its way",
        ),
        Ok(AnswerSubmission::Invalid(why)) => error(StatusCode::BAD_REQUEST, "invalid", why),
        Err(err) => internal(err),
    }
}

fn no_record() -> Response {
    error(
        StatusCode::CONFLICT,
        "agent_has_no_record",
        "the agent never created this session; start a new one in the same project",
    )
}

fn lifecycle_response(state: &AppState, id: &str) -> Response {
    match state.store.find_session(id) {
        Ok(Some(s)) => (
            StatusCode::ACCEPTED,
            Json(LifecycleResponse {
                session_id: s.id,
                lifecycle: s.lifecycle,
            }),
        )
            .into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => internal(err),
    }
}

/// Explicit park of an attached session: 202 with the lifecycle once the
/// host's `session_parked` is ingested. Only that fact answers it: a close
/// that overtakes the park ends the actor, whose `not_attached` answers
/// 409 and leaves the session closed.
async fn park(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    park_authorized(state, id, None).await
}
pub(crate) async fn park_authorized(
    state: AppState,
    id: String,
    external: Option<crate::external_control::Command>,
) -> Response {
    let session = match state.store.find_session(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    };
    if session.lifecycle != "active" || !state.hub.is_ready(&session.host_id) {
        return error(StatusCode::CONFLICT, "not_attached", "the session is not attached");
    }
    // Only to hosts that announced it (ACP core §3.3).
    if !state.hub.has_capability(&session.host_id, Capability::Park) {
        return error(
            StatusCode::CONFLICT,
            "park_unsupported",
            "this host cannot park sessions; close the session instead",
        );
    }
    let park_event = match state.store.record_park_authorized(&id, external.as_ref()) {
        Ok(event) => event,
        Err(err) => return internal(err),
    };
    let park_event_id = park_event.event_id;
    state.hub.publish(park_event);
    let request_id = uuid::Uuid::now_v7().to_string();
    let frame = CollectorFrame::ParkSession {
        request_id: request_id.clone(),
        session_id: id.clone(),
    };
    match crate::external_control::guarded_request(
        &state,
        external.as_ref(),
        "park",
        &request_id,
        state
            .hub
            .request_for_session(&session.host_id, &request_id, &id, frame, TEARDOWN_TIMEOUT),
    )
    .await
    {
        Ok(_) => lifecycle_response(&state, &id),
        Err(err) => {
            if !matches!(&err, RequestError::DeliveryUnknown)
                && let Err(error) = state.store.release_rejected_park(&id, park_event_id)
            {
                return internal(error);
            }
            request_failed(err)
        }
    }
}

/// Where closing a session stands (ACP core §4.8), for `close` and
/// `delete` (plan 9a decision 5).
pub(crate) enum Closing {
    /// Closed: by its host just now, or already.
    Closed,
    /// It has no adapter the collector can reach, as read: to be closed
    /// collector-side, while it is still this (A4).
    Unattached(Unattached),
    /// Refused, or the host's answer is not known: this response.
    Answer(Response),
}

/// Close `session` through its host if it is attached there: a start in
/// flight on a reachable host is refused; an active session on a reachable
/// host gets a durable close request and `close_session`, waiting for its
/// end. A host that answers `not_attached` no longer has it: it is closed
/// collector-side here. A close whose delivery is unknown stays requested
/// and is re-sent after the host's next handshake.
pub(crate) async fn close_through_host(state: &AppState, session: &SessionRow) -> Closing {
    close_through_host_authorized(state, session, None).await
}
async fn close_through_host_authorized(
    state: &AppState,
    session: &SessionRow,
    external: Option<&crate::external_control::Command>,
) -> Closing {
    close_through_host_with_archive_authorized(state, session, false, external).await
}
async fn close_through_host_with_archive_authorized(
    state: &AppState,
    session: &SessionRow,
    archive: bool,
    external: Option<&crate::external_control::Command>,
) -> Closing {
    let judged = Unattached {
        lifecycle: session.lifecycle.clone(),
        presumed_parked: session.presumed_parked,
    };
    let reachable = state.hub.is_ready(&session.host_id);
    match session.lifecycle.as_str() {
        "closed" | "archived" => return Closing::Closed,
        "starting" if reachable => {
            return Closing::Answer(error(
                StatusCode::CONFLICT,
                "starting",
                "the session is starting; close it once the start settles",
            ));
        }
        "active" if reachable => {}
        _ => return Closing::Unattached(judged),
    }
    let id = &session.id;
    match state.store.record_close_with_archive_authorized(id, archive, external) {
        Ok(event) => state.hub.publish(event),
        Err(err) if err.to_string() == "attachment_changed" => {
            return Closing::Answer(error(
                StatusCode::CONFLICT,
                "attachment_changed",
                "the session changed while closing",
            ));
        }
        Err(err) => return Closing::Answer(internal(err)),
    }
    let request_id = uuid::Uuid::now_v7().to_string();
    let frame = CollectorFrame::CloseSession {
        request_id: request_id.clone(),
        session_id: id.clone(),
    };
    match crate::external_control::guarded_request(
        state,
        external,
        "close",
        &request_id,
        state
            .hub
            .request_for_session(&session.host_id, &request_id, id, frame, TEARDOWN_TIMEOUT),
    )
    .await
    {
        // Only `session_closed` answers a close. A `session_parked` that
        // overtakes it (an idle reap or adapter exit) does not: ingest
        // already turns that park into `closed`, since a close was
        // requested, and the ended actor answers the queued close
        // `not_attached`, below.
        Ok(_) => Closing::Closed,
        // The host no longer has it (or went away before the close was
        // sent): nothing left to stop, so closed collector-side, while it
        // is still as read (A4; a close request changes neither). Closing
        // an already closed session changes nothing, so a delete goes on.
        Err(RequestError::Rejected { code, .. }) if code == "not_attached" => Closing::Unattached(judged),
        Err(RequestError::NotConnected) => Closing::Unattached(judged),
        Err(err) => Closing::Answer(request_failed(err)),
    }
}

/// Close: attached sessions are closed by their host (`session_closed`);
/// anything else is closed immediately.
#[derive(Default)]
struct CloseOptions {
    archive: bool,
}

impl<'de> Deserialize<'de> for CloseOptions {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            #[serde(default)]
            archive: bool,
        }
        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = CloseOptions;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("close options object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let fields = Fields::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(CloseOptions {
                    archive: fields.archive,
                })
            }
        }
        deserializer.deserialize_map(Object)
    }
}
async fn close(State(state): State<AppState>, Path(id): Path<String>, request: axum::extract::Request) -> Response {
    use axum::extract::FromRequest;
    let (parts, body) = request.into_parts();
    let bytes = match tokio::time::timeout(Duration::from_secs(30), axum::body::to_bytes(body, 1024)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "the request body is too large",
            );
        }
        Err(_) => {
            let mut response = error(
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "request body deadline exceeded",
            );
            response
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
            return response;
        }
    };
    let options = if bytes.is_empty() {
        CloseOptions::default()
    } else {
        let request = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
        match ApiJson::<CloseOptions>::from_request(request, &state).await {
            Ok(ApiJson(options)) => options,
            Err(rejection) => return rejection.into_response(),
        }
    };
    if options.archive {
        close_with_archive_authorized(state, id, true, None).await
    } else {
        close_authorized(state, id, None).await
    }
}
pub(crate) async fn close_authorized(
    state: AppState,
    id: String,
    external: Option<crate::external_control::Command>,
) -> Response {
    close_with_archive_authorized(state, id, false, external).await
}
pub(crate) async fn close_with_archive_authorized(
    state: AppState,
    id: String,
    archive: bool,
    external: Option<crate::external_control::Command>,
) -> Response {
    let session = match state.store.find_session(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    };
    if archive && matches!(session.lifecycle.as_str(), "closed" | "archived") {
        let response = crate::workspaces::archive_authorized(state.clone(), id.clone(), external).await;
        return if response.status().is_success() {
            lifecycle_response(&state, &id)
        } else {
            response
        };
    }
    match close_through_host_with_archive_authorized(&state, &session, archive, external.as_ref()).await {
        Closing::Closed => lifecycle_response(&state, &id),
        Closing::Unattached(judged) => {
            match state
                .store
                .close_now_with_archive_authorized(&id, archive, external.as_ref(), Some(&judged))
            {
                Ok(events) => {
                    for event in events {
                        state.hub.publish(event);
                    }
                    lifecycle_response(&state, &id)
                }
                Err(err) if err.to_string() == "attachment_changed" => error(
                    StatusCode::CONFLICT,
                    "attachment_changed",
                    "the session changed while closing",
                ),
                Err(err) => internal(err),
            }
        }
        Closing::Answer(response) => response,
    }
}

/// Delete (ACP core §4.10; plan 9a decision 5), behind step-up, which the
/// route checks before this reads anything. Closed as `close` closes it,
/// then deleted in one transaction that requires it closed, or closes it
/// there while it is still as judged unattached (A4): 409 with the
/// lifecycle if something moved it on meanwhile (a resume). 200 with what
/// became of the agent's own transcript on the host (plan 9d decision 7).
///
/// A session closed without its host (`unconfirmed`) is closed by that
/// host when it reconciles next (decision 4). Its host may be back by the
/// time the delete commits: a reconciliation that ran between this read and
/// the commit left a listed active session as it was, so the judgement
/// still held, and the delete went ahead. If the host is ready now, it is
/// sent `close_session` here (`finish_delete`), with nobody waiting for the
/// answer; if the commit came before it was ready, its connection finds the
/// tombstone once it is (`ws::ready`, after `mark_ready`). A `not_attached`
/// answer is only logged: a tombstone has nothing left to close. A
/// connection kicked between the two sends neither; its next reconcile
/// closes the session.
async fn delete_session(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let session = match state.store.find_session(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    };
    let unattached = match close_through_host(&state, &session).await {
        Closing::Closed => None,
        Closing::Unattached(judged) => Some(judged),
        Closing::Answer(response) => return response,
    };
    let forgets = match finish_delete(&state, &session, unattached.as_ref()) {
        Ok(forgets) => forgets,
        Err(response) => return *response,
    };
    // The agent's own transcript on the host, best effort (plan 9d
    // decisions 5 and 7): what the host answers within the wait, or why it
    // is still pending. A purge counts these (`forget::after_purge`).
    let host_transcript = crate::forget::after_delete(&state, &forgets).await;
    // The worktree it worked in, if kept (redesign 2026-12 §11.5): read
    // after the delete, so a failure here never undoes it.
    let workspace = state.store.tombstone_workspace(&id).unwrap_or_else(|err| {
        tracing::warn!(session_id = %id, error = %err, "deleted session's workspace not read");
        None
    });
    (
        StatusCode::OK,
        Json(DeleteResult {
            host_transcript,
            workspace,
        }),
    )
        .into_response()
}

/// The delete itself, once `close_through_host` has judged `session`: what
/// it left for the host to remove (plan 9d decision 2), or the answer.
pub(crate) fn finish_delete(
    state: &AppState,
    session: &SessionRow,
    unattached: Option<&Unattached>,
) -> Result<HostForgets, Box<Response>> {
    let id = &session.id;
    match state.store.delete_session(id, unattached) {
        // Only `session_deleted`: what a collector-side close wrote went
        // with the session, in the same transaction.
        Ok(Deletion::Done {
            event,
            unconfirmed,
            forgets,
        }) => {
            tracing::info!(session_id = %id, unconfirmed, "session deleted");
            state.hub.publish(event);
            if unconfirmed {
                close_deleted_on_host(state, &session.host_id, id);
            }
            Ok(*forgets)
        }
        Ok(Deletion::Refused(lifecycle)) => Err(Box::new(error(
            StatusCode::CONFLICT,
            &lifecycle,
            format!("the session is {lifecycle} now; delete it again once that settles"),
        ))),
        Ok(Deletion::NotFound) => Err(Box::new(error(StatusCode::NOT_FOUND, "not_found", "no such session"))),
        Err(err) => Err(Box::new(internal(err))),
    }
}

/// `GET /api/settings/host-removals` (plan 9d decision 7): what deletes
/// left to remove on hosts, pending or final. Read-only, so no step-up.
async fn host_removals(State(state): State<AppState>) -> Response {
    match state.store.host_removals() {
        Ok(records) => {
            let items: Vec<HostRemovalItem> = records.into_iter().map(crate::forget::listed).collect();
            Json(items).into_response()
        }
        Err(err) => internal(err),
    }
}

/// `DELETE /api/settings/host-removals/{id}` (plan 9d O10), behind step-up:
/// dismiss one, which is then neither retried nor listed. 204, or 404.
async fn dismiss_host_removal(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.dismiss_forget(&id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "not_found", "no such host removal"),
        Err(err) => internal(err),
    }
}

/// A session deleted `unconfirmed` (closed without its host): its host may
/// be ready by now (it reconciled after the judgement), so it is sent
/// `close_session`. Nobody waits for the answer, which changes nothing on a
/// tombstone. `notify` sends only to a host that is ready. A delete's and a
/// purge's (plan 9c decision 10d) both.
pub(crate) fn close_deleted_on_host(state: &AppState, host_id: &str, session_id: &str) {
    state.hub.notify(
        host_id,
        CollectorFrame::CloseSession {
            request_id: uuid::Uuid::now_v7().to_string(),
            session_id: session_id.to_string(),
        },
    );
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    after: i64,
    #[serde(default = "default_limit")]
    limit: u32,
}

fn default_limit() -> u32 {
    500
}

/// The session's timeline; 404 for an unknown or deleted session (plan 9a
/// A10).
async fn events(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<EventsQuery>) -> Response {
    match state.store.find_session(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    match state.store.events(&id, q.after, q.limit.min(5000)) {
        Ok(list) => Json(list).into_response(),
        Err(err) => internal(err),
    }
}

fn sse_event(e: &EventDto) -> Event {
    Event::default()
        .id(e.event_id.to_string())
        .event("event")
        .data(serde_json::to_string(e).expect("event serializes"))
}

/// The SSE messages for one stored event: the event, then `catalog_changed`
/// with the same id if it changed the catalogue (and `catalog` is asked
/// for), and `pending_changed` with the same id if it concerns a pending
/// request (ACP core §9). Both are derived from the stored row, so a replay
/// from `Last-Event-ID` sends them too, and both carry what they describe
/// as it stands when the message is sent (plan 6b decision 4: the
/// catalogue has parts that change apart, the config and the commands, so
/// one built from the event alone would wipe the part it does not carry).
fn sse_messages(store: &Store, e: &EventDto, catalog: bool) -> Vec<Result<Event, Infallible>> {
    let mut out = vec![Ok(sse_event(e))];
    if catalog
        && changes_catalogue(e)
        && let Ok(Some(catalog)) = store.catalog(&e.session_id)
    {
        out.push(Ok(Event::default()
            .id(e.event_id.to_string())
            .event("catalog_changed")
            .data(serde_json::to_string(&catalog).expect("catalog serializes"))));
    }
    if let Some(pending) = pending_in(store, e) {
        out.push(Ok(Event::default()
            .id(e.event_id.to_string())
            .event("pending_changed")
            .data(serde_json::to_string(&pending).expect("pending request serializes"))));
    }
    out
}

/// The pending request a stored event concerns, as it stands now.
fn pending_in(store: &Store, e: &EventDto) -> Option<PendingItem> {
    if !matches!(
        e.kind.as_str(),
        "pending_opened"
            | "pending_resolved"
            | "pending_cancelled"
            | "answer_submitted"
            | "answer_result"
            | "answer_cancelled"
    ) {
        return None;
    }
    let pending_id = e.body.get("pending_id")?.as_str()?;
    store.pending_item(pending_id).ok().flatten()
}

/// Attachment transitions change the available steering capability. Host
/// extracts can also replace the configuration, commands, or source policy.
pub(crate) fn changes_catalogue(e: &EventDto) -> bool {
    if matches!(
        e.kind.as_str(),
        "session_started"
            | "presumed_parked"
            | "reattached"
            | "session_parked"
            | "operator_closed"
            | "session_closed"
            | "host_restarted"
    ) {
        return true;
    }
    if !matches!(e.kind.as_str(), "config_applied" | "acp_update") {
        return false;
    }
    let Some(indexed) = e.body.get("indexed") else {
        return false;
    };
    serde_json::from_value::<Indexed>(indexed.clone()).is_ok_and(|indexed| {
        indexed.current_config().is_some() || indexed.commands.is_some() || indexed.mcp_source_policy.is_some()
    })
}

/// Events one page of a stream's replay reads (smoke test #1, F2): the
/// replay holds at most one page at a time, and reads the next only once
/// the client has taken the last, so a session's history is never loaded
/// whole.
pub const REPLAY_PAGE: u32 = 500;

/// A replay in pages of `REPLAY_PAGE` events, from after `cursor`, read
/// with `fetch(after, limit)` one page per poll. `cursor` moves past each
/// page as it is read, so it ends at the last event replayed. A short page
/// is the last; an error is sent and ends the replay.
fn replay_pages<E>(
    cursor: Arc<AtomicI64>,
    fetch: impl FnMut(i64, u32) -> Result<Vec<EventDto>, E>,
) -> impl Stream<Item = Result<Vec<EventDto>, E>> {
    stream::unfold(Some(fetch), move |fetch| {
        let cursor = cursor.clone();
        async move {
            let mut fetch = fetch?;
            match fetch(cursor.load(Ordering::SeqCst), REPLAY_PAGE) {
                Ok(page) if page.is_empty() => None,
                Ok(page) => {
                    if let Some(last) = page.last() {
                        cursor.store(last.event_id, Ordering::SeqCst);
                    }
                    let more = page.len() >= REPLAY_PAGE as usize;
                    Some((Ok(page), more.then_some(fetch)))
                }
                Err(err) => Some((Err(err), None)),
            }
        }
    })
}

/// The SSE messages of one replayed page. The catalogue once per page,
/// after the last event of the page that changed it: every
/// `catalog_changed` carries the whole catalogue as it stands, so one per
/// event would only repeat it (the review's A6, P-23); and one held back
/// to a later page would carry an id older than the events before it.
fn page_messages(store: &Store, page: &[EventDto]) -> Vec<Result<Event, Infallible>> {
    let last_catalogue = page.iter().rposition(changes_catalogue);
    page.iter()
        .enumerate()
        .flat_map(|(at, e)| sse_messages(store, e, Some(at) == last_catalogue))
        .collect()
}

fn resync_required() -> Event {
    Event::default().event("resync_required").data("{}")
}

/// The replayed pages as SSE, `render`ed, then `follow`. A failed page
/// sends `resync_required` and ends the stream: `follow` would skip the
/// events after it. The items are SSE messages, or anything a message
/// converts into (the stream's end mark, plan 9a A10).
fn replay_then_follow<E: std::fmt::Display, M: From<Result<Event, Infallible>>>(
    replay: impl Stream<Item = Result<Vec<EventDto>, E>>,
    mut render: impl FnMut(&[EventDto]) -> Vec<M>,
    follow: impl Stream<Item = M>,
) -> impl Stream<Item = M> {
    let failed = Arc::new(AtomicBool::new(false));
    let replay = {
        let failed = failed.clone();
        replay.flat_map(move |page| {
            stream::iter(match page {
                Ok(page) => render(&page),
                Err(err) => {
                    tracing::error!(error = %err, "replaying a session stream");
                    failed.store(true, Ordering::SeqCst);
                    vec![M::from(Ok(resync_required()))]
                }
            })
        })
    };
    // Polled only once the replay is done.
    let follow = stream::once(async move { (!failed.load(Ordering::SeqCst)).then_some(follow) })
        .filter_map(std::future::ready)
        .flatten();
    replay.chain(follow)
}

/// The session's events as SSE: replays from `Last-Event-ID`, then follows
/// live events, until the collector shuts down, the operator's session
/// that opened it ends (3b decision 7), or it sends the session's
/// `session_deleted` (plan 9a A10). 404 for an unknown or deleted session
/// (ACP core §9); the replay reads the events table a page at a time
/// (`REPLAY_PAGE`), and a failed read sends `resync_required` and ends the
/// stream.
async fn stream_session(
    State(state): State<AppState>,
    Extension(operator_session): Extension<Authenticated>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    match state.store.find_session(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such session"),
        Err(err) => return internal(err),
    }
    let after: i64 = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // Subscribe before reading the backlog so nothing falls between them.
    let live = BroadcastStream::new(state.hub.subscribe());
    // The last event sent: the replay moves it, and the live events are
    // filtered by it only once the replay is done, so an event both read
    // in a page and published live is sent once. Nothing is lost between
    // them because event ids grow in commit order (`AUTOINCREMENT`, one
    // writing connection), an event is published only once committed, and
    // an event stored unapplied is never applied later nor published.
    let cursor = Arc::new(AtomicI64::new(after));
    let replay = {
        let store = state.store.clone();
        let session = id.clone();
        replay_pages(cursor.clone(), move |after, limit| store.events(&session, after, limit))
    };
    let session = id.clone();
    let store = state.store.clone();
    let follow = {
        let store = store.clone();
        live.filter_map(move |item| {
            let session = session.clone();
            let store = store.clone();
            let last = cursor.load(Ordering::SeqCst);
            async move {
                match item {
                    Ok(e) if e.session_id == session && e.event_id > last => {
                        Some(with_end_mark(sse_messages(&store, &e, true), ends_stream(&e)))
                    }
                    Ok(_) => None,
                    // Lagged: tell the client to refetch instead of skipping silently.
                    Err(_) => Some(vec![Some(Ok(resync_required()))]),
                }
            }
        })
        .flat_map(stream::iter)
    };
    // The replay up to the event that ends the stream, if a page holds it,
    // and an end mark after it, which ends the stream at once, not at the
    // next message.
    let render = move |page: &[EventDto]| {
        let end = page.iter().position(ends_stream);
        let page = end.map_or(page, |end| &page[..=end]);
        with_end_mark(page_messages(&store, page), end.is_some())
    };
    let stream = replay_then_follow(replay, render, follow)
        .take_while(|message| std::future::ready(message.is_some()))
        .filter_map(std::future::ready)
        .take_until(state.shutdown.clone().cancelled_owned())
        .take_until(hennery_kernel::auth::session_ended(
            state.operator.clone(),
            operator_session,
        ));
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

/// The event after which a session's stream ends: its tombstone (plan 9a
/// A10), after which nothing of it is written again.
fn ends_stream(e: &EventDto) -> bool {
    e.kind == "session_deleted"
}

/// `messages` as a stream's items, with the end mark (`None`) after them
/// if `ends`.
fn with_end_mark(messages: Vec<Result<Event, Infallible>>, ends: bool) -> Vec<Option<Result<Event, Infallible>>> {
    messages.into_iter().map(Some).chain(ends.then_some(None)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[tokio::test]
    async fn session_stream_disables_proxy_buffering() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let state = AppState::new(
            Store::open(&db).unwrap(),
            hennery_kernel::hosts::Hosts::open(&db).unwrap(),
            hennery_kernel::operator::Operator::open(&db).unwrap(),
        );
        state.store.create_session("s", "h", "a", "/p", "hat", None).unwrap();
        let authenticated = Authenticated {
            session_id: "test".into(),
            owner_id: state.store.owner_id().into(),
            last_step_up_at: None,
            expires_at: i64::MAX,
            slid: false,
        };
        let response = stream_session(
            State(state),
            Extension(authenticated),
            Path("s".into()),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/event-stream");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        assert_eq!(response.headers().get("x-accel-buffering").unwrap(), "no");
    }

    #[tokio::test]
    async fn review_reopening_event_updates_the_legacy_pending_stream() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let state = AppState::new(
            crate::store::Store::open(&db).unwrap(),
            hennery_kernel::hosts::Hosts::open(&db).unwrap(),
            hennery_kernel::operator::Operator::open(&db).unwrap(),
        );
        state.store.create_session("s1", "h", "a", "/p", "hat", None).unwrap();
        state
            .store
            .ingest("s1", 1, &SessionBody::session_started("r", "agent"))
            .unwrap();
        state
            .store
            .ingest(
                "s1",
                2,
                &SessionBody::PendingOpened {
                    pending_id: "q".into(),
                    indexed: Indexed {
                        pending: Some(Box::new(hennery_proto::frames::PendingExtract {
                            id: "q".into(),
                            kind: hennery_proto::frames::PendingKind::Elicitation,
                            option_ids: None,
                            title: None,
                        })),
                        ..Default::default()
                    },
                    payload: serde_json::json!({}),
                },
            )
            .unwrap();
        let event = EventDto {
            kind: "answer_cancelled".into(),
            body: serde_json::json!({"pending_id":"q"}),
            ..event(3)
        };
        let messages = sse_messages(&state.store, &event, false);
        assert_eq!(messages.len(), 2);
        let text = format!("{:?}", messages[1]);
        assert!(
            text.contains("pending_changed") && text.contains(r#"\"answered\":false"#),
            "{text}"
        );
    }

    fn event(event_id: i64) -> EventDto {
        EventDto {
            event_id,
            session_id: "s1".into(),
            host_seq: None,
            kind: "acp_update".into(),
            body: serde_json::json!({}),
            ts: String::new(),
        }
    }

    /// Every `(after, limit)` a history was read with.
    type Reads = Arc<Mutex<Vec<(i64, u32)>>>;

    /// A history of `len` events, ids 1 to `len`, and its reads.
    fn history(len: i64) -> (Reads, impl FnMut(i64, u32) -> Result<Vec<EventDto>, ()>) {
        let reads = Arc::new(Mutex::new(Vec::new()));
        let log = reads.clone();
        let fetch = move |after: i64, limit: u32| {
            log.lock().unwrap().push((after, limit));
            Ok((after + 1..=len).take(limit as usize).map(event).collect())
        };
        (reads, fetch)
    }

    /// Smoke test #1, F2: the replay reads one page at a time, and the next
    /// only when the client takes it, never the whole history at once.
    #[tokio::test]
    async fn a_replay_reads_one_bounded_page_per_poll() {
        let page = i64::from(REPLAY_PAGE);
        let (reads, fetch) = history(2 * page + 7);
        let cursor = Arc::new(AtomicI64::new(0));
        let mut pages = Box::pin(replay_pages(cursor.clone(), fetch));
        let first = pages.next().await.unwrap().unwrap();
        assert_eq!(first.len(), REPLAY_PAGE as usize);
        assert_eq!(*reads.lock().unwrap(), [(0, REPLAY_PAGE)]);
        assert_eq!(cursor.load(Ordering::SeqCst), page);
        // Bounded: a replay that never moves on fails here instead of hanging.
        let rest: Vec<_> = pages.take(3).map(Result::unwrap).collect().await;
        assert_eq!(rest.iter().map(Vec::len).collect::<Vec<_>>(), [page as usize, 7]);
        assert_eq!(
            *reads.lock().unwrap(),
            [(0, REPLAY_PAGE), (page, REPLAY_PAGE), (2 * page, REPLAY_PAGE)]
        );
        assert_eq!(cursor.load(Ordering::SeqCst), 2 * page + 7);
    }

    /// A history of exactly whole pages ends on the empty read after them.
    #[tokio::test]
    async fn a_replay_of_whole_pages_ends_on_an_empty_read() {
        let page = i64::from(REPLAY_PAGE);
        let (reads, fetch) = history(page);
        let pages: Vec<_> = replay_pages(Arc::new(AtomicI64::new(0)), fetch).take(3).collect().await;
        assert_eq!(pages.len(), 1);
        assert_eq!(reads.lock().unwrap().len(), 2);
    }

    /// A failed read is sent, and nothing is read after it.
    #[tokio::test]
    async fn a_failed_read_ends_the_replay() {
        let reads = Arc::new(Mutex::new(0));
        let count = reads.clone();
        let fetch = move |_: i64, _: u32| -> Result<Vec<EventDto>, ()> {
            *count.lock().unwrap() += 1;
            Err(())
        };
        let pages: Vec<_> = replay_pages(Arc::new(AtomicI64::new(0)), fetch).collect().await;
        assert_eq!(pages, [Err(())]);
        assert_eq!(*reads.lock().unwrap(), 1);
    }

    fn one_message_each(page: &[EventDto]) -> Vec<Result<Event, Infallible>> {
        page.iter().map(|_| Ok(Event::default())).collect()
    }

    fn one_live() -> impl Stream<Item = Result<Event, Infallible>> {
        stream::iter([Ok(Event::default())])
    }

    /// The replay, then the live events.
    #[tokio::test]
    async fn the_live_events_follow_the_replay() {
        let replay = stream::iter([Ok::<_, &str>(vec![event(1), event(2)])]);
        let sent: Vec<_> = replay_then_follow(replay, one_message_each, one_live()).collect().await;
        assert_eq!(sent.len(), 3);
    }

    /// A failed page sends `resync_required` and ends the stream: the live
    /// events would skip the events after it.
    #[tokio::test]
    async fn a_failed_page_ends_the_stream_without_the_live_events() {
        let replay = stream::iter([Ok(vec![event(1)]), Err("disk")]);
        let sent: Vec<_> = replay_then_follow(replay, one_message_each, one_live()).collect().await;
        assert_eq!(sent.len(), 2);
    }

    /// Plan 8c: the hub's refusal to send servers answers 409
    /// `mcp_isolation_unavailable`, on a start and on a resume alike.
    #[tokio::test]
    async fn an_undeliverable_mcp_delivery_answers_409_mcp_isolation_unavailable() {
        for response in [
            request_failed(RequestError::McpUndeliverable),
            resume_failed(RequestError::McpUndeliverable),
        ] {
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["code"], "mcp_isolation_unavailable", "{body}");
        }
    }
}

/// A delete against a host's reconciliation (plan 9a, the whole-branch
/// review's race). Its window, between `reconcile_host`'s commit and
/// `mark_ready`, has no await point, so these tests do not race it: they
/// call the steps the route and the host's connection run, in each order
/// the window allows, over a connection registered with a channel of
/// their own.
#[cfg(test)]
mod delete_race_tests {
    use super::*;
    use crate::ws::{after_reconcile, ready};
    use hennery_kernel::hosts::Hosts;
    use hennery_kernel::operator::Operator;
    use hennery_proto::frames::{AttachedSession, Capabilities, SessionBody};
    use std::collections::{HashMap, HashSet};
    use tokio::sync::mpsc;

    const HOST: &str = "host-1";

    struct Fixture {
        state: AppState,
        rx: mpsc::UnboundedReceiver<CollectorFrame>,
        tx: mpsc::UnboundedSender<CollectorFrame>,
        conn_id: u64,
        _dir: tempfile::TempDir,
    }

    /// A collector's state, and `HOST` connected but not yet reconciled.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let state = AppState::new(
            Store::open(&db).unwrap(),
            Hosts::open(&db).unwrap(),
            Operator::open(&db).unwrap(),
        );
        let (tx, rx) = mpsc::unbounded_channel();
        let conn_id = state
            .hub
            .register(HOST, tx.clone(), Capabilities::default(), Default::default())
            .unwrap()
            .conn_id;
        Fixture {
            state,
            rx,
            tx,
            conn_id,
            _dir: dir,
        }
    }

    fn session(f: &Fixture, id: &str, started: bool) -> SessionRow {
        f.state
            .store
            .create_session(id, HOST, "fake", "/tmp", "hat-1", None)
            .unwrap();
        if started {
            f.state
                .store
                .ingest(id, 1, &SessionBody::session_started("r0", "a1"))
                .unwrap();
        }
        f.state.store.find_session(id).unwrap().unwrap()
    }

    fn listed(id: &str) -> Vec<AttachedSession> {
        vec![AttachedSession {
            ending: None,
            session_id: id.into(),
            last_seq: 1,
            open_turn_id: None,
        }]
    }

    /// The route's judgement while the host is not ready: unattached, as
    /// read.
    async fn judged_unattached(f: &Fixture, session: &SessionRow) -> Unattached {
        match close_through_host(&f.state, session).await {
            Closing::Unattached(judged) => judged,
            _ => panic!("expected the session judged unattached"),
        }
    }

    /// The `close_session` frames sent to the host so far.
    fn closes(f: &mut Fixture) -> Vec<String> {
        let mut ids = Vec::new();
        while let Ok(frame) = f.rx.try_recv() {
            if let CollectorFrame::CloseSession { session_id, .. } = frame {
                ids.push(session_id);
            }
        }
        ids
    }

    /// The delete commits after the reconciliation and before the host is
    /// ready: the route cannot reach the host, so its connection, once
    /// ready, finds the tombstone and closes it.
    #[tokio::test]
    async fn a_delete_committed_before_the_host_is_ready_is_closed_by_its_connection() {
        let mut f = fixture();
        let s = session(&f, "s1", true);
        let attached = listed("s1");
        let mut reconcile_closes = HashMap::new();
        let done = f.state.store.reconcile_host(HOST, &attached).unwrap();
        let closed = after_reconcile(&f.state, HOST, &[], done, &f.tx, &mut reconcile_closes);
        assert!(closed.is_empty());
        let judged = judged_unattached(&f, &s).await;
        assert!(finish_delete(&f.state, &s, Some(&judged)).is_ok());
        assert!(
            closes(&mut f).is_empty(),
            "the host is not ready: the route sends nothing"
        );
        ready(
            &f.state,
            HOST,
            f.conn_id,
            &attached,
            &closed,
            &f.tx,
            &mut reconcile_closes,
        )
        .unwrap();
        assert_eq!(closes(&mut f), ["s1"]);
        // Tracked, so a `not_attached` answer finds its session.
        assert_eq!(reconcile_closes.values().filter(|s| *s == "s1").count(), 1);
    }

    /// The route judged the session while its host was not ready, and the
    /// delete commits once it is: the connection's check came too early,
    /// so the route closes it.
    #[tokio::test]
    async fn a_delete_committed_after_the_host_is_ready_is_closed_by_the_route() {
        let mut f = fixture();
        let s = session(&f, "s1", true);
        let attached = listed("s1");
        let mut reconcile_closes = HashMap::new();
        let done = f.state.store.reconcile_host(HOST, &attached).unwrap();
        let closed = after_reconcile(&f.state, HOST, &[], done, &f.tx, &mut reconcile_closes);
        let judged = judged_unattached(&f, &s).await;
        ready(
            &f.state,
            HOST,
            f.conn_id,
            &attached,
            &closed,
            &f.tx,
            &mut reconcile_closes,
        )
        .unwrap();
        assert!(closes(&mut f).is_empty(), "nothing is deleted yet");
        assert!(finish_delete(&f.state, &s, Some(&judged)).is_ok());
        assert_eq!(closes(&mut f), ["s1"]);
    }

    /// The same window for a purge (plan 9c decision 10d): the purge read
    /// the hat's session while its host was not ready, and deletes it once
    /// the host is, so the purge closes it.
    #[tokio::test]
    async fn a_purge_committed_after_the_host_is_ready_closes_the_session_on_it() {
        let mut f = fixture();
        session(&f, "s1", true);
        let attached = listed("s1");
        let mut reconcile_closes = HashMap::new();
        let read = f.state.store.hat_sessions("hat-1").unwrap();
        let done = f.state.store.reconcile_host(HOST, &attached).unwrap();
        let closed = after_reconcile(&f.state, HOST, &[], done, &f.tx, &mut reconcile_closes);
        ready(
            &f.state,
            HOST,
            f.conn_id,
            &attached,
            &closed,
            &f.tx,
            &mut reconcile_closes,
        )
        .unwrap();
        assert!(closes(&mut f).is_empty(), "nothing is deleted yet");
        let mut purged = crate::hats::PurgedSessions::default();
        for session in read {
            crate::hats::delete_as_read(&f.state, session, &mut purged).unwrap();
        }
        assert_eq!(purged.deleted, 1);
        assert_eq!(purged.unconfirmed, ["s1"]);
        assert_eq!(closes(&mut f), ["s1"]);
    }

    /// A tombstone the reconciliation itself closes gets one
    /// `close_session`, not a second from the check after `mark_ready`.
    #[tokio::test]
    async fn a_delete_committed_before_the_reconciliation_is_closed_once() {
        let mut f = fixture();
        let s = session(&f, "s1", true);
        let attached = listed("s1");
        let judged = judged_unattached(&f, &s).await;
        assert!(finish_delete(&f.state, &s, Some(&judged)).is_ok());
        let mut reconcile_closes = HashMap::new();
        let done = f.state.store.reconcile_host(HOST, &attached).unwrap();
        let closed = after_reconcile(&f.state, HOST, &[], done, &f.tx, &mut reconcile_closes);
        assert_eq!(closed, HashSet::from(["s1".to_string()]));
        ready(
            &f.state,
            HOST,
            f.conn_id,
            &attached,
            &closed,
            &f.tx,
            &mut reconcile_closes,
        )
        .unwrap();
        assert_eq!(closes(&mut f), ["s1"]);
    }

    /// The route's own `starting` arm (plan 9a decision 5): refused before
    /// the store is asked, which would refuse it too.
    #[tokio::test]
    async fn a_starting_session_on_a_ready_host_is_refused_by_the_route() {
        let f = fixture();
        let s = session(&f, "s1", false);
        f.state.hub.mark_ready(HOST, f.conn_id);
        let Closing::Answer(response) = close_through_host(&f.state, &s).await else {
            panic!("expected a refusal");
        };
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "starting", "{body}");
        assert_eq!(f.state.store.find_session("s1").unwrap().unwrap().lifecycle, "starting");
    }
}

/// Plan 8e: a start or resume the hub refused to send (`McpUndeliverable`,
/// a reconnect between the decision and the frame, with no await between
/// them for a test to step into) fails the session with
/// `mcp_isolation_unavailable` and answers 409 with it (api-8e-8f A2); one
/// whose host went away fails `host_offline`, as before.
#[cfg(test)]
mod not_sent_tests {
    use super::*;
    use hennery_kernel::hosts::{Enrollment, Hosts};
    use hennery_kernel::operator::Operator;

    fn state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let state = AppState::new(
            Store::open(&db).unwrap(),
            Hosts::open(&db).unwrap(),
            Operator::open(&db).unwrap(),
        );
        (dir, state)
    }

    async fn answer(response: Response) -> (StatusCode, serde_json::Value) {
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn resume_accepts_legacy_empty_bodies_and_rejects_invalid_protocol_requests() {
        let (_dir, state) = state();
        for (body, content_type, expected) in [
            ("", None, StatusCode::NOT_FOUND),
            ("{}", Some("application/json"), StatusCode::NOT_FOUND),
            (r#"{"protocol":"v2"}"#, Some("application/json"), StatusCode::NOT_FOUND),
            (
                r#"{"protocol":"secret-invalid"}"#,
                Some("application/json"),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                r#"{"unexpected":true}"#,
                Some("application/json"),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            ("{", Some("application/json"), StatusCode::BAD_REQUEST),
            ("{}", Some("text/plain"), StatusCode::UNSUPPORTED_MEDIA_TYPE),
        ] {
            let mut request = axum::extract::Request::builder().method("POST");
            if let Some(content_type) = content_type {
                request = request.header(header::CONTENT_TYPE, content_type);
            }
            let response = resume(
                State(state.clone()),
                Path("missing".into()),
                request.body(axum::body::Body::from(body)).unwrap(),
            )
            .await;
            let (status, response) = answer(response).await;
            assert_eq!(status, expected, "{body}: {response}");
            assert!(!response.to_string().contains("secret-invalid"));
        }
        let request = axum::extract::Request::builder()
            .body(axum::body::Body::from("x".repeat(1025)))
            .unwrap();
        let (status, _) = answer(resume(State(state), Path("missing".into()), request).await).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn accepted_queue_receipt_survives_a_notification_failure_without_inviting_a_duplicate_send() {
        let (_dir, state) = state();
        state.store.create_session("s1", "h", "a", "/p", "hat", None).unwrap();
        state
            .store
            .ingest("s1", 1, &SessionBody::session_started("start", "agent"))
            .unwrap();
        state.store.conn().execute_batch("CREATE TRIGGER refuse_queue_notification BEFORE INSERT ON events WHEN NEW.kind='queue_changed' BEGIN SELECT RAISE(ABORT,'notification unavailable'); END;").unwrap();
        let checked = content::check(vec![serde_json::json!({"type":"text","text":"only once"})]).unwrap();
        let (status, body) = answer(accept_queued_prompt(&state, "s1", &checked, None)).await;
        let queue = state.store.operator_prompt_queue("s1").unwrap();
        assert_eq!(queue.len(), 1, "the queue commit already succeeded");
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["queue_id"], queue[0].id);
        state
            .store
            .conn()
            .execute_batch("DROP TRIGGER refuse_queue_notification;")
            .unwrap();
        let mut events = state.hub.subscribe();
        state.store.flush_prompt_queue_changes(&state.hub).unwrap();
        assert_eq!(
            events.try_recv().unwrap().kind,
            "queue_changed",
            "durable dirty state repairs publication"
        );
        assert_eq!(state.store.operator_prompt_queue("s1").unwrap().len(), 1);
    }

    #[tokio::test]
    async fn operator_can_retry_a_pre_dispatch_failure_only_once() {
        let (_dir, state) = state();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let registration = state
            .hub
            .register("h", tx, Default::default(), Default::default())
            .unwrap();
        state
            .hosts
            .register(
                "h",
                &Enrollment {
                    public_key: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".into(),
                    name: "test".into(),
                    platform: "test".into(),
                    host_version: "test".into(),
                },
                0,
            )
            .unwrap();
        let hat = state.hosts.host("h").unwrap().unwrap().default_hat_id;
        state.store.create_session("s1", "h", "a", "/p", &hat, None).unwrap();
        let checked = content::check(vec![serde_json::json!({"type":"text","text":"deliver this once"})]).unwrap();
        state
            .store
            .ingest("s1", 1, &SessionBody::session_started("start", "agent"))
            .unwrap();
        let first = state.store.enqueue_operator_prompt("s1", &checked).unwrap();
        let attempted = state.store.enqueue_operator_prompt("s1", &checked).unwrap();
        state
            .store
            .fail_unavailable_operator_queue("s1", "configuration_unavailable")
            .unwrap();
        state
            .store
            .conn()
            .execute(
                "UPDATE session_operations SET turn_id='previous-attempt' WHERE operation_id=?1",
                [&attempted],
            )
            .unwrap();
        let queue = state.store.operator_prompt_queue("s1").unwrap();
        assert_eq!(queue[0].retryable, Some(true));
        assert_eq!(queue[1].retryable, None);
        let retry = |id: &str| retry_queued_prompt(State(state.clone()), Path(("s1".into(), id.into())));
        assert_eq!(answer(retry(&first).await).await.1["code"], "host_offline");
        state.hub.mark_ready("h", registration.conn_id);
        assert_eq!(
            answer(retry(&attempted).await).await.1["code"],
            "queue_retry_unavailable"
        );
        let (status, body) = answer(retry(&first).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body[0]["id"], first);
        assert_eq!(body[0]["state"], "queued");
        assert_eq!(answer(retry(&first).await).await.0, StatusCode::CONFLICT);
        assert!(
            state
                .store
                .dispatch_operator_prompt("s1", &state.hub, &mut None, None)
                .unwrap()
        );
        assert!(matches!(rx.try_recv().unwrap(), CollectorFrame::Prompt { content, .. }
            if content[0]["text"] == "deliver this once"));
        assert!(
            !state
                .store
                .dispatch_operator_prompt("s1", &state.hub, &mut None, None)
                .unwrap()
        );
    }

    fn failure(state: &AppState, id: &str) -> (String, Option<String>) {
        let row = state.store.find_session(id).unwrap().unwrap();
        (row.lifecycle, row.failure_reason)
    }

    #[tokio::test]
    async fn a_start_refused_for_its_servers_fails_mcp_isolation_unavailable() {
        let (_dir, state) = state();
        assert!(state.store.create_session("s1", "h", "a", "/p", "hat", None).unwrap());
        let (status, body) = answer(start_not_sent(&state, "s1", RequestError::McpUndeliverable)).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::CONFLICT, Some(MCP_UNDELIVERABLE))
        );
        assert_eq!(failure(&state, "s1"), ("failed".into(), Some(MCP_UNDELIVERABLE.into())));
    }

    #[tokio::test]
    async fn a_start_never_sent_to_a_gone_host_fails_host_offline() {
        let (_dir, state) = state();
        assert!(state.store.create_session("s1", "h", "a", "/p", "hat", None).unwrap());
        let (status, body) = answer(start_not_sent(&state, "s1", RequestError::NotConnected)).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::CONFLICT, Some("host_offline"))
        );
        assert_eq!(failure(&state, "s1"), ("failed".into(), Some("host_offline".into())));
    }

    #[tokio::test]
    async fn a_resume_refused_for_its_servers_fails_mcp_isolation_unavailable() {
        let (_dir, state) = state();
        assert!(state.store.create_session("s1", "h", "a", "/p", "hat", None).unwrap());
        let (status, body) = answer(resume_not_sent(&state, "s1", RequestError::McpUndeliverable)).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::CONFLICT, Some(MCP_UNDELIVERABLE))
        );
        assert_eq!(failure(&state, "s1"), ("failed".into(), Some(MCP_UNDELIVERABLE.into())));
    }

    /// Skills spec §8: a host without `hook_sets` is refused the resume
    /// with its own reason, not the servers'.
    #[tokio::test]
    async fn a_resume_refused_for_its_hook_sets_fails_hook_sets_unsupported() {
        let (_dir, state) = state();
        assert!(state.store.create_session("s1", "h", "a", "/p", "hat", None).unwrap());
        let (status, body) = answer(resume_not_sent(&state, "s1", RequestError::HookSetsUnsupported)).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::CONFLICT, Some(HOOK_SETS_UNSUPPORTED))
        );
        assert_eq!(
            failure(&state, "s1"),
            ("failed".into(), Some(HOOK_SETS_UNSUPPORTED.into()))
        );
    }

    #[tokio::test]
    async fn a_resume_never_sent_to_a_gone_host_fails_host_offline() {
        let (_dir, state) = state();
        assert!(state.store.create_session("s1", "h", "a", "/p", "hat", None).unwrap());
        let (status, body) = answer(resume_not_sent(&state, "s1", RequestError::NotConnected)).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::CONFLICT, Some("host_offline"))
        );
        assert_eq!(failure(&state, "s1"), ("failed".into(), Some("host_offline".into())));
    }

    /// The host's words in a refusal are answered with any token redacted
    /// (decision 11).
    #[tokio::test]
    async fn a_refusals_message_is_answered_redacted() {
        let token = format!("{}{}", hennery_gateway::tokens::SESSION_TOKEN_PREFIX, "0a".repeat(32));
        let rejected = |code: &str| RequestError::Rejected {
            code: code.into(),
            message: format!("the agent said {token}"),
        };
        let mut answers = Vec::new();
        for code in ["start_failed", MCP_UNDELIVERABLE] {
            answers.extend([request_failed(rejected(code)), resume_failed(rejected(code))]);
        }
        for response in answers {
            let (_, body) = answer(response).await;
            let message = body["message"].as_str().unwrap();
            assert!(!message.contains(&token) && message.contains("<redacted>"), "{message}");
        }
    }
}

#[cfg(test)]
mod acp_protocol_defaults_tests {
    use super::*;
    use hennery_proto::frames::AcpProtocolPreference as P;
    #[test]
    fn omitted_protocol_inherits_and_explicit_v1_wins() {
        for (extra, expected) in [
            (serde_json::json!({}), P::V2),
            (serde_json::json!({"protocol":"v1"}), P::V1),
        ] {
            let mut value = serde_json::json!({"host_id":"h","agent":"a","cwd":"/tmp"});
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let mut req: StartSessionRequest = serde_json::from_value(value).unwrap();
            let defaults = SessionConfig {
                protocol: P::V2,
                ..Default::default()
            };
            fill_defaults(&mut req.config, defaults, req.protocol_explicit);
            assert_eq!(req.config.protocol, expected);
        }
    }

    /// A saved value the host's catalogue knows and does not offer is left to
    /// the agent; a security value stays; without a catalogue all stay.
    #[test]
    fn saved_defaults_are_filled_only_where_the_catalogue_offers_them() {
        use hennery_proto::delegation_host::{CatalogFreshness, HostCatalog, SecurityClassification};
        use hennery_proto::frames::ConfigValue;
        let saved = || SessionConfig {
            model: Some("retired".into()),
            mode: Some("bypass".into()),
            axes: [
                ("fast".to_string(), ConfigValue::Bool(true)),
                ("effort".to_string(), ConfigValue::Id("high".into())),
                ("sandbox".to_string(), ConfigValue::Bool(false)),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let catalog = HostCatalog {
            agent: "a".into(),
            adapter_revision: "r".into(),
            config_options: vec![
                serde_json::json!({"id":"model","type":"select","options":[{"value":"small"}]}),
                serde_json::json!({"id":"mode","type":"select","options":[{"value":"default"}]}),
                serde_json::json!({"id":"effort","type":"select","options":[{"value":"high"}]}),
            ],
            defaults: SessionConfig::default(),
            security: SecurityClassification {
                known: true,
                axes: [("sandbox".to_string(), vec![ConfigValue::Bool(true)])]
                    .into_iter()
                    .collect(),
            },
            freshness: CatalogFreshness::Cached,
            saved_at: Some(1),
        };
        let pruned = offered_defaults(&catalog, saved());
        assert_eq!(pruned.model, None);
        assert_eq!(pruned.mode.as_deref(), Some("bypass"));
        assert_eq!(pruned.axes.keys().cloned().collect::<Vec<_>>(), ["effort", "sandbox"]);
        let unknown = HostCatalog {
            config_options: vec![],
            ..catalog
        };
        assert_eq!(offered_defaults(&unknown, saved()), saved());
    }
}
