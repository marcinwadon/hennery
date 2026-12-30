//! Host endpoints (kernel spec §4, §8): the host list, minting pairing
//! codes, enrollment, renaming or re-hatting a host, and revoke. They live beside the session API because the collector's
//! only HTTP router is here for now; the registry itself is the kernel's
//! (`hennery_kernel::hosts`).

use crate::AppState;
use crate::api::{error, internal};
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router, middleware};
use hennery_kernel::hats::HostChange;
use hennery_kernel::hosts::{EnrollOutcome, Enrollment, HostRecord, Revoke, TooManyPairingCodes};
use hennery_kernel::json::ApiJson;
use hennery_kernel::lifecycle::LifecycleHooks;
use hennery_kernel::secret::{rfc3339, unix_now};
use hennery_proto::frames::Capability;
use hennery_proto::frames::CollectorFrame;
use hennery_proto::rest::{
    EnrollRequest, EnrollResponse, HostItem, McpAgentDelivery, PairingCodeResponse, SetHostAgentRequest,
    UpdateHostRequest,
};
use std::time::{Duration, Instant};

/// How long a revoke waits for the host's socket task to let go.
const REVOKE_DISCONNECT_BOUND: Duration = Duration::from_secs(10);

/// Routes that need the operator's session (minting a code, changing a
/// host and revoking one a fresh step-up too: kernel spec §3.4, plan 5a
/// decision 8), and enrollment, which is authenticated by its code alone
/// and so sits outside that layer (kernel spec §3.3).
pub fn router(state: AppState) -> Router {
    let operator = hennery_kernel::auth::operator_only(
        Router::new()
            .route("/api/hosts", get(list_hosts))
            .route(
                "/api/hosts/pairing-codes",
                post(mint_pairing_code).route_layer(middleware::from_fn(hennery_kernel::auth::require_step_up)),
            )
            .route(
                "/api/hosts/{id}",
                // `.route_layer` covers only the methods chained before it:
                // a method added after it would run without step-up.
                delete(revoke_host)
                    .patch(update_host)
                    .route_layer(middleware::from_fn(hennery_kernel::auth::require_step_up)),
            )
            .route(
                "/api/hosts/{id}/agents/{agent}",
                put(set_agent).route_layer(middleware::from_fn(hennery_kernel::auth::require_step_up)),
            ),
        state.operator.clone(),
    );
    let code_authenticated = Router::new().route("/api/hosts/enroll", post(enroll));
    operator.merge(code_authenticated).with_state(state)
}

/// `POST /api/hosts/pairing-codes`: 201 with a fresh code.
async fn mint_pairing_code(State(state): State<AppState>) -> Response {
    match state.hosts.mint_pairing_code(unix_now()) {
        Ok(code) => (
            StatusCode::CREATED,
            Json(PairingCodeResponse {
                code: code.code,
                expires_at: rfc3339(code.expires_at),
            }),
        )
            .into_response(),
        Err(err) if err.is::<TooManyPairingCodes>() => error(StatusCode::CONFLICT, "too_many_codes", err.to_string()),
        Err(err) => internal(err),
    }
}

/// `POST /api/hosts/enroll`: 201 `{host_id}`. Every attempt counts against
/// the client's address until it pairs a host (kernel spec §4.1); once that
/// address is locked out, attempts are answered 429 without the code being
/// looked at.
async fn enroll(
    State(state): State<AppState>,
    address: hennery_kernel::client_address::ClientAddress,
    ApiJson(req): ApiJson<EnrollRequest>,
) -> Response {
    let now = Instant::now();
    if let Err(retry_after) = state.enroll_limiter.attempt(address.effective, now) {
        let mut response = error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many wrong pairing codes from this address; try again later",
        );
        let secs = retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0);
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(secs));
        return response;
    }
    let enrollment = Enrollment {
        public_key: req.public_key,
        name: req.name,
        host_version: req.host_version,
        platform: req.platform,
    };
    match state.hosts.enroll(&req.code, &enrollment, unix_now()) {
        Ok(EnrollOutcome::Enrolled { host_id }) => {
            state.enroll_limiter.succeeded(address.effective);
            tracing::info!(%host_id, name = %enrollment.name, "host paired");
            (StatusCode::CREATED, Json(EnrollResponse { host_id })).into_response()
        }
        Ok(EnrollOutcome::InvalidCode) => error(
            StatusCode::UNAUTHORIZED,
            "invalid_code",
            "the pairing code is unknown, used or expired",
        ),
        Ok(EnrollOutcome::AlreadyPaired { .. }) => error(
            StatusCode::CONFLICT,
            "already_paired",
            "a host with this key is paired already",
        ),
        Ok(EnrollOutcome::Invalid(why)) => error(StatusCode::BAD_REQUEST, "invalid", why),
        Err(err) => internal(err),
    }
}

/// `DELETE /api/hosts/{id}`: revoke a host (kernel spec §4.3), 200 with its
/// entry. In this order: the registry refuses its `hello`s from now on, its
/// gateway tokens are revoked and their streams cut, its live connection is
/// closed and gone, and only then are its sessions parked, so no
/// reconciliation on that connection can bring them back.
/// Repeating it repeats the steps, which heals a revoke cut short.
async fn revoke_host(State(state): State<AppState>, Path(host_id): Path<String>) -> Response {
    match state.hosts.revoke(&host_id, unix_now()) {
        Ok(Revoke::NotFound) => return error(StatusCode::NOT_FOUND, "not_found", "no such host"),
        Ok(Revoke::Revoked | Revoke::AlreadyRevoked) => {}
        Err(err) => return internal(err),
    }
    // Its gateway tokens, with what is open on them, at once (plan 8e; the
    // security review's finding 2): not only after the wait below, which a
    // connection that does not close holds up for its whole bound.
    // On failure it goes on: the disconnect is the stronger control, and
    // `on_host_revoked` revokes the tokens again below (the
    // re-confirmation's note 2).
    if let Err(err) = state.store.revoke_host_tokens(&host_id) {
        tracing::error!(%host_id, "revoking the host's gateway tokens at once failed: {err:#}");
    }
    if !state.hub.disconnect_and_wait(&host_id, REVOKE_DISCONNECT_BOUND).await {
        tracing::warn!(%host_id, "the revoked host's connection did not close in time");
    }
    // The revoke dropped the host's skill assignments and bumped the skills
    // revision: the other hosts get the new revision, or their states would
    // read `pending` until the next skills write.
    if let Err(err) = crate::skills_sync::broadcast_skills(&state.hosts, &state.hub) {
        tracing::warn!(%host_id, error = %format!("{err:#}"), "cannot send the hosts their skills after a revoke");
    }
    if let Err(err) = state.on_host_revoked(&host_id) {
        return internal(err);
    }
    tracing::info!(%host_id, "host revoked");
    match state.hosts.host(&host_id) {
        Ok(Some(record)) => Json(host_item(&state, record)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "no such host"),
        Err(err) => internal(err),
    }
}

/// `PATCH /api/hosts/{id}`: rename a host or change its default hat
/// (kernel spec §4.3), 200 with its entry. A new default hat applies to the
/// sessions started on the host from now on. Stored sessions keep their hat
/// (umbrella §8.2: changing rules does not re-bucket history), so a parked
/// one that no rule covers is refused at its resume (`hat_mismatch`, ACP
/// core §4.3) until the operator re-assigns it.
async fn update_host(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    ApiJson(req): ApiJson<UpdateHostRequest>,
) -> Response {
    match state
        .hosts
        .update_host(&host_id, req.name.as_deref(), req.default_hat_id.as_deref())
    {
        Ok(HostChange::Done) => {}
        Ok(HostChange::NotFound) => return error(StatusCode::NOT_FOUND, "not_found", "no such host"),
        Ok(HostChange::HatNotAllowed(hat)) => return crate::api::hat_not_allowed(&state, &hat, &host_id),
        Ok(HostChange::Invalid(why)) => return error(StatusCode::BAD_REQUEST, "invalid", why),
        Err(err) => return internal(err),
    }
    match state.hosts.host(&host_id) {
        Ok(Some(record)) => Json(host_item(&state, record)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "no such host"),
        Err(err) => internal(err),
    }
}

/// How long a switch waits for the host to take it: the host answers at
/// once, a download still running.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(30);

/// An agent name as the hosts spell them: lowercase letters, digits and
/// dashes, 32 at most.
fn is_agent_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `PUT /api/hosts/{id}/agents/{agent}` (redesign 2026-12 §9.1): turn an
/// agent on or off for a host, 200 with the host's entry once the host
/// took the switch (a download may still be running: the entry says so).
/// Only the owner, stepped up; never a plugin or an MCP client. The host
/// gets the agent's name and the switch, nothing else, and refuses a name
/// its own manifest does not pin (`unknown_agent`), a fixed list
/// (`fixed_agents`) or a switch it could not record (`switch_failed`).
async fn set_agent(
    State(state): State<AppState>,
    Path((host_id, agent)): Path<(String, String)>,
    ApiJson(req): ApiJson<SetHostAgentRequest>,
) -> Response {
    if !is_agent_name(&agent) {
        return error(StatusCode::BAD_REQUEST, "invalid", "not an agent name");
    }
    match state.hosts.host(&host_id) {
        Ok(Some(record)) if record.revoked_at.is_none() => {}
        Ok(Some(_)) => return error(StatusCode::CONFLICT, "revoked", "this host is revoked"),
        Ok(None) => return error(StatusCode::NOT_FOUND, "not_found", "no such host"),
        Err(err) => return internal(err),
    }
    if !state.hub.is_ready(&host_id) {
        return error(
            StatusCode::CONFLICT,
            "host_offline",
            "the host is offline: turn the agent on or off when it is back",
        );
    }
    if !state.hub.has_capability(&host_id, Capability::AgentSwitch) {
        return error(
            StatusCode::CONFLICT,
            "host_needs_update",
            "Hennery on this host is too old to switch agents: update it there first",
        );
    }
    let request_id = format!("agent-{}", uuid::Uuid::now_v7());
    let outcome = state
        .hub
        .probe(
            &host_id,
            &request_id,
            CollectorFrame::SetAgent {
                request_id: request_id.clone(),
                agent: agent.clone(),
                enabled: req.enabled,
            },
            SWITCH_TIMEOUT,
        )
        .await;
    match outcome {
        Ok(_) => {}
        Err(crate::hub::RequestError::Rejected { code, message }) => {
            let code = match code.as_str() {
                "fixed_agents" | "unknown_agent" | "switch_failed" => code,
                _ => "switch_failed".to_string(),
            };
            let message = if hennery_kernel::hosts::is_displayable_text(&message, 512) {
                message
            } else {
                "the host refused the switch".to_string()
            };
            return error(StatusCode::CONFLICT, &code, message);
        }
        Err(crate::hub::RequestError::NotConnected) => {
            return error(StatusCode::CONFLICT, "host_offline", "the host went offline");
        }
        Err(crate::hub::RequestError::Unsupported) => {
            return error(
                StatusCode::CONFLICT,
                "host_needs_update",
                "Hennery on this host is too old to switch agents: update it there first",
            );
        }
        Err(_) => {
            return error(
                StatusCode::CONFLICT,
                "timeout",
                "the host did not answer in time: read the hosts again",
            );
        }
    }
    match state.hosts.host(&host_id) {
        Ok(Some(record)) => Json(host_item(&state, record)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "not_found", "no such host"),
        Err(err) => internal(err),
    }
}

/// A registry entry as the API shows it, with whether it is connected.
pub(crate) fn host_item(state: &AppState, record: HostRecord) -> HostItem {
    let agents = state.store.host_agents(&record.id).ok().flatten();
    // Plan 8e decision E7: per agent, from the latest accepted `hello`, and
    // only for a host that takes servers at all (one without says so by
    // its capabilities). The one mapping, `McpAgentDelivery::of`.
    let mcp_source_policies = record
        .mcp_isolation
        .as_ref()
        .map(|isolation| {
            isolation
                .0
                .iter()
                .map(|(agent, how)| {
                    let modes = [
                        hennery_proto::mcp_source::McpSourcePolicy::ManagedOnly,
                        hennery_proto::mcp_source::McpSourcePolicy::ManagedPlusNative,
                    ]
                    .into_iter()
                    .filter(|policy| policy.supported(&record.capabilities, *how))
                    .collect();
                    (agent.clone(), modes)
                })
                .collect()
        })
        .unwrap_or_default();
    let mcp_delivery = record
        .mcp_isolation
        .filter(|_| record.capabilities.has(Capability::McpServers))
        .map(|isolation| {
            isolation
                .0
                .into_iter()
                .map(|(agent, how)| (agent, McpAgentDelivery::of(how)))
                .collect()
        });
    HostItem {
        agents_fixed: agents.as_ref().map(|a| a.fixed),
        agents_reported_at: agents.as_ref().map(|a| rfc3339(a.reported_at)),
        agents: agents.map(|a| a.agents),
        mcp_source_policies: Some(mcp_source_policies),
        mcp_delivery,
        connected: state.hub.is_ready(&record.id),
        host_id: record.id,
        name: record.name,
        platform: record.platform,
        host_version: record.host_version,
        capabilities: record.capabilities,
        default_hat_id: record.default_hat_id,
        workspace_roots: record.workspace_roots,
        created_at: rfc3339(record.created_at),
        last_seen_at: record.last_seen_at.map(rfc3339),
        revoked_at: record.revoked_at.map(rfc3339),
    }
}

/// `GET /api/hosts`: every paired host, oldest first.
async fn list_hosts(State(state): State<AppState>) -> Response {
    match state.hosts.list() {
        Ok(records) => {
            let items: Vec<HostItem> = records.into_iter().map(|r| host_item(&state, r)).collect();
            Json(items).into_response()
        }
        Err(err) => internal(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hennery_kernel::operator::Operator;
    use hennery_proto::frames::{AgentIsolation, Capabilities, McpIsolation};

    fn record(capabilities: Capabilities, isolation: Option<AgentIsolation>) -> HostRecord {
        HostRecord {
            id: "h".into(),
            name: "h".into(),
            platform: "linux".into(),
            host_version: "1".into(),
            capabilities,
            default_hat_id: "hat".into(),
            workspace_roots: vec![],
            created_at: 0,
            last_seen_at: None,
            revoked_at: None,
            mcp_isolation: isolation,
        }
    }

    /// Plan 8e decision E7: per agent, through the one mapping, and only for
    /// a host that takes servers at all; none before its first `hello`.
    #[test]
    fn a_hosts_delivery_is_shown_only_when_it_takes_servers() {
        let state = AppState::new(
            crate::store::Store::open_in_memory().unwrap(),
            hennery_kernel::hosts::Hosts::open_in_memory().unwrap(),
            Operator::open_in_memory().unwrap(),
        );
        let isolation = AgentIsolation(
            [
                ("claude".to_string(), McpIsolation::ClaudeStrict),
                ("codex".to_string(), McpIsolation::None),
            ]
            .into(),
        );
        let takes = Capabilities(vec![Capability::McpServers]);
        let shown = host_item(&state, record(takes.clone(), Some(isolation.clone()))).mcp_delivery;
        assert_eq!(
            shown,
            Some(
                [
                    ("claude".to_string(), McpAgentDelivery::Isolated),
                    ("codex".to_string(), McpAgentDelivery::DefaultHatOnly),
                ]
                .into()
            )
        );
        assert_eq!(
            host_item(&state, record(Capabilities::default(), Some(isolation))).mcp_delivery,
            None
        );
        assert_eq!(host_item(&state, record(takes, None)).mcp_delivery, None);
    }
}
