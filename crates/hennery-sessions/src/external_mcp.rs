//! Stateless MCP 2025 HTTP adapter for scoped external clients. No operator
//! cookie, delegated session token or machine activity grant authenticates it.
use crate::{
    AppState,
    external_clients::{ExternalIdentity, NewClient},
};
use axum::handler::Handler;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    middleware,
    routing::{any, delete, get},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

const VERSION: &str = "2025-11-25";
/// Single-message profiles shared with the optional stdio bridge. March 2025
/// allowed batches, which this bounded adapter does not implement.
pub const PROTOCOL_VERSIONS: &[&str] = &[VERSION, "2025-06-18"];
pub(crate) const MAX_BODY: usize = 64 * 1024;
fn private(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    response
}
pub fn router(state: AppState) -> Router {
    let manage = Router::new()
        .route(
            "/api/external-clients/{id}/work",
            get(crate::external_work::list)
                .post(crate::external_work::consent.layer(middleware::from_fn(hennery_kernel::auth::require_step_up))),
        )
        .route(
            "/api/external-clients",
            get(list).post(issue.layer(middleware::from_fn(hennery_kernel::auth::require_step_up))),
        )
        .route(
            "/api/external-clients/{id}",
            delete(revoke).route_layer(middleware::from_fn(hennery_kernel::auth::require_step_up)),
        );
    hennery_kernel::auth::operator_only(manage, state.operator.clone())
        .with_state(state.clone())
        .merge(
            Router::new()
                .route("/mcp/external/hennery", any(endpoint))
                .with_state(state),
        )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantPage {
    #[serde(default)]
    after: String,
}
async fn list(State(state): State<AppState>, Query(page): Query<GrantPage>) -> Response {
    match state.store.external_clients_after(&page.after) {
        Ok(rows) => private(Json(rows)),
        Err(e) if e.to_string() == "invalid_arguments" => {
            crate::api::error(StatusCode::BAD_REQUEST, "invalid_arguments", "invalid cursor")
        }
        Err(e) => crate::api::internal(e),
    }
}
async fn issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    hennery_kernel::json::ApiJson(input): hennery_kernel::json::ApiJson<NewClient>,
) -> Response {
    if let Err(response) = crate::external_oauth::fresh_operator(&state, &headers) {
        return *response;
    }
    match state.store.issue_external_client(&input) {
        Ok((client, token)) => private((StatusCode::CREATED, Json(json!({"client":client,"token":token})))),
        Err(e) if e.to_string() == "invalid_grant" => crate::api::error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "review hat, host, canonical roots and expiration",
        ),
        Err(e) => crate::api::internal(e),
    }
}
async fn revoke(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.revoke_external_client(&id) {
        Ok(true) => private(StatusCode::NO_CONTENT),
        Ok(false) => crate::api::error(StatusCode::NOT_FOUND, "not_found", "no such client"),
        Err(e) => crate::api::internal(e),
    }
}
fn rpc(id: Value, code: i32, message: &str) -> Response {
    private(Json(
        json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
    ))
}
fn result(id: Value, value: Value) -> Response {
    private(Json(json!({"jsonrpc":"2.0","id":id,"result":value})))
}
fn tools(identity: &ExternalIdentity, work: crate::external_work::Access) -> Vec<Value> {
    let mut tools = vec![
        json!({"name":"hennery_capabilities","description":"Read this external client's effective scope, session-control capability and limits.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"host_list","description":"List only hosts explicitly granted to this external client.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"workspace_list","description":"List explicitly granted canonical roots, not arbitrary files or other projects.","inputSchema":{"type":"object","properties":{"host_id":{"type":"string"}},"required":["host_id"],"additionalProperties":false}}),
    ];
    if identity.client.read_metadata {
        tools.push(json!({"name":"session_list","description":"Read bounded session metadata (acp_protocol is the negotiated version, null if unknown; acp_fallback is the recorded fallback reason) and shared work observations within this external client's explicit hat/host/root and session grant. Response excerpts and plans require transcript consent. Background not_reported is not an empty task inventory; queue.external covers only this client's prompts. Follow next_cursor; a page is not an all-sessions completion verdict. Never acknowledges unseen activity.","inputSchema":{"type":"object","properties":{"after":{"type":"string","maxLength":128},"limit":{"type":"integer","minimum":1,"maximum":50},"filters":{"type":"object","properties":{"hat_id":{"type":"string"},"host_id":{"type":"string"},"agent":{"type":"string"},"cwd":{"type":"string"},"lifecycle":{"type":"string"},"activity":{"type":"string"},"query":{"type":"string"},"agent_session_id":{"type":"string"},"sidebar_pinned":{"type":"boolean"}},"additionalProperties":false}},"additionalProperties":false}}));
        tools.push(json!({"name":"session_get","description":"Read one authorized session's metadata (acp_protocol is the negotiated version, null if unknown; acp_fallback is the recorded fallback reason) and shared work observations. Response excerpts and plans require transcript consent. Missing background telemetry does not establish completion. Reading never acknowledges activity or answers permissions.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","minLength":1,"maxLength":128}},"required":["session_id"],"additionalProperties":false}}));
    }
    tools.extend(crate::external_work::tools(work));
    for tool in &mut tools {
        let name = tool["name"].as_str().unwrap_or_default();
        let write = matches!(name, "work_import" | "work_create_ticket" | "work_edit_ticket");
        tool["annotations"] = json!({"readOnlyHint":!write,"destructiveHint":name=="work_edit_ticket","idempotentHint":true,"openWorldHint":false});
        tool["outputSchema"] =
            json!({"type":"object","properties":{"data":{}},"required":["data"],"additionalProperties":false});
    }
    tools.extend(crate::external_control::tools(identity));
    tools.extend(crate::external_tools::tools(identity));
    tools.extend(crate::external_usage::tool(identity));
    tools.extend(crate::external_attachments::tools(identity));
    tools
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    name: String,
    #[serde(default = "empty_args")]
    arguments: Value,
    /// Protocol metadata is transport data, never grant or caller identity.
    #[serde(default, rename = "_meta")]
    _meta: serde_json::Map<String, Value>,
}
fn empty_args() -> Value {
    json!({})
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostArg {
    host_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionArg {
    session_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default)]
    after: String,
    #[serde(default = "default_limit")]
    limit: u32,
    filters: Option<crate::external_clients::SessionFilters>,
}
fn default_limit() -> u32 {
    25
}
fn arguments<T: serde::de::DeserializeOwned>(v: Value) -> anyhow::Result<T> {
    serde_json::from_value(v).map_err(|_| anyhow::anyhow!("invalid_arguments"))
}
fn invoke(state: &AppState, identity: &ExternalIdentity, call: Call) -> anyhow::Result<Value> {
    let roots = state.store.external_roots(identity)?; // Recheck even for capabilities.
    let before_roots = roots.clone();
    let value = match call.name.as_str() {
        "hennery_capabilities" => {
            let _: std::collections::BTreeMap<String, Value> = arguments(call.arguments.clone())?;
            anyhow::ensure!(call.arguments == json!({}), "invalid_arguments");
            json!({"client_id":identity.client.client_id,"hat_id":identity.client.hat_id,"scope":identity.client.scope,"hats":state.store.external_hats(identity)?,"revision":identity.client.revision,"expires_at":(!identity.client.never_expires).then_some(identity.client.expires_at),"never_expires":identity.client.never_expires,"existing_sessions":identity.client.existing_sessions,"read_events":identity.client.read_events,"read_metadata":identity.client.read_metadata,"read_transcript":identity.client.read_transcript,"history":"entries","execution":identity.client.control_sessions,"prompt_delivery":if identity.client.control_sessions {json!({"modes":["auto","queue"],"default":"auto"})}else{Value::Null},"max_page":50,"limits":{"session_capacity":identity.client.session_capacity,"create_rate":{"limit":crate::external_control_store::CREATE_RATE_LIMIT,"window_secs":crate::external_control_store::CREATE_RATE_WINDOW_SECS},"pending_operations":crate::external_control_store::PENDING_OPERATION_LIMIT,"operation_receipts":crate::external_control_store::OPERATION_RECEIPT_LIMIT,"max_page":50},"permissions":"operator_ui","source_policy":"server_resolved_per_hat_actual_acp"})
        }
        "host_list" => {
            anyhow::ensure!(call.arguments == json!({}), "invalid_arguments");
            let mut rows = vec![];
            let mut ids = std::collections::BTreeSet::new();
            for root in roots {
                if !ids.insert(root.host_id.clone()) {
                    continue;
                }
                if let Some(host) = state.hosts.host(&root.host_id)? {
                    rows.push(json!({"host_id":host.id,"name":host.name,"connected":state.hub.is_ready(&root.host_id),"agents":state.hub.runtime_ids(&root.host_id)}));
                }
            }
            json!({"hosts":rows})
        }
        "workspace_list" => {
            let arg: HostArg = arguments(call.arguments)?;
            let roots: Vec<_> = roots.into_iter().filter(|r| r.host_id == arg.host_id).collect();
            anyhow::ensure!(!roots.is_empty(), "not_found");
            json!({"roots":roots})
        }
        "session_list" => {
            let page: Page = arguments(call.arguments)?;
            let rows = state.store.external_sessions_filtered(
                identity,
                &page.after,
                None,
                page.limit,
                &page.filters.unwrap_or_default(),
            )?;
            let next = if rows.len() == page.limit as usize {
                rows.last().map(|s| s.session_id.clone())
            } else {
                None
            };
            json!({"sessions":rows,"next_cursor":next})
        }
        "session_get" => {
            let arg: SessionArg = arguments(call.arguments)?;
            let row = state
                .store
                .external_sessions(identity, "", Some(&arg.session_id), 1)?
                .into_iter()
                .next()
                .ok_or_else(|| anyhow::anyhow!("not_found"))?;
            json!({"session":row,"detail":state.store.external_detail(identity,&arg.session_id)?})
        }
        _ => anyhow::bail!("unknown_tool"),
    };
    // Metadata authorization linearizes at its Store query gate. This final
    // check catches grant/root revocation, not session changes after collection;
    // an already-authorized metadata snapshot may finish after reassignment.
    anyhow::ensure!(
        state.store.external_roots(identity)? == before_roots,
        "external_unauthenticated"
    );
    anyhow::ensure!(serde_json::to_vec(&value)?.len() <= 256 * 1024, "result_too_large");
    Ok(json!({"data":value}))
}
async fn endpoint(
    State(state): State<AppState>,
    address: hennery_kernel::client_address::ClientAddress,
    req: Request,
) -> Response {
    let Some(_permit) = state.external_admission.try_acquire(address.effective) else {
        return crate::external_oauth::at_capacity();
    };
    let headers = req.headers();
    if let Some(origin) = headers.get(header::ORIGIN)
        && (headers.get_all(header::ORIGIN).iter().count() != 1
            || !state
                .operator
                .public_url()
                .is_some_and(|url| origin.to_str().ok() == Some(url.origin())))
    {
        return private(StatusCode::FORBIDDEN);
    }
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let token = auth
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if auth.next().is_some() {
        return crate::external_oauth::challenge(&state);
    }
    let resource = state
        .operator
        .public_url()
        .map(|p| format!("{}/mcp/external/hennery", p.origin()))
        .unwrap_or_default();
    let identity = match token.map(|t| state.store.authenticate_external_resource(t, &resource)) {
        Some(Ok(Some(i))) => i,
        Some(Err(e)) => return crate::api::internal(e),
        _ => return crate::external_oauth::challenge(&state),
    };
    if req.method() != Method::POST {
        let mut response = private(StatusCode::METHOD_NOT_ALLOWED);
        response
            .headers_mut()
            .insert(header::ALLOW, header::HeaderValue::from_static("POST"));
        return response;
    }
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(';').next() == Some("application/json"))
    {
        return private(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let protocol_headers = headers.clone();
    let bytes =
        match tokio::time::timeout(Duration::from_secs(5), axum::body::to_bytes(req.into_body(), MAX_BODY)).await {
            Ok(Ok(b)) => b,
            Ok(Err(_)) => {
                return private((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(json!({"error":"request_too_large","max_request_bytes":MAX_BODY})),
                ));
            }
            Err(_) => return private(StatusCode::REQUEST_TIMEOUT),
        };
    let request: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return rpc(Value::Null, -32700, "parse_error"),
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let profile = match crate::external_mcp_profile::validate(&protocol_headers, &request) {
        Ok(profile) => profile,
        Err(response) => return *response,
    };
    if state.store.external_roots(&identity).is_err() {
        return crate::external_oauth::challenge(&state);
    }
    if !request.is_object()
        || request.get("jsonrpc") != Some(&json!("2.0"))
        || request.get("method").and_then(Value::as_str).is_none()
        || (request.get("id").is_some() && !id.is_string() && !id.is_i64() && !id.is_u64())
    {
        return rpc(Value::Null, -32600, "invalid_request");
    }
    if request.get("id").is_none() {
        return private(StatusCode::ACCEPTED);
    }
    let response = match request.get("method").and_then(Value::as_str) {
        Some("server/discover") if profile == crate::external_mcp_profile::Profile::Modern => {
            let mut discovery = crate::external_mcp_profile::discover();
            if !identity.client.read_events {
                discovery["capabilities"]
                    .as_object_mut()
                    .map(|caps| caps.remove("events"));
            }
            result(id, discovery)
        }
        Some("initialize") if profile == crate::external_mcp_profile::Profile::Legacy => {
            let offered = request
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(VERSION);
            let version = if PROTOCOL_VERSIONS.contains(&offered) {
                offered
            } else {
                VERSION
            };
            let instructions = concat!(
                "Scoped external session management. Authentication and scope errors apply to this external client. ",
                "Inside an attached Hennery session, use its built-in hennery and hennery_peers servers when available. ",
                "Use request_key for retry-safe mutations and operation_get/session_wait for outcomes. ",
                "For Work, consult work_capabilities per project and use work_operation_get for receipts. ",
                "Conversation access and session control require separate consent. Permission requests stay in Hennery's operator UI."
            );
            result(
                id,
                json!({"protocolVersion":version,"capabilities":if identity.client.read_events {json!({"tools":{},"events":{}})}else{json!({"tools":{}})},"serverInfo":{"name":"hennery-external","version":env!("CARGO_PKG_VERSION")},"instructions":instructions}),
            )
        }
        Some("events/list" | "events/subscribe" | "events/unsubscribe" | "events/stream")
            if !identity.client.read_events =>
        {
            crate::external_oauth::scope_challenge(
                &state,
                "hennery:discover hennery:sessions:read hennery:events:subscribe",
            )
        }
        Some("events/list") => {
            let valid = request.get("params").is_none_or(|params| {
                params.as_object().is_some_and(|p| {
                    p.iter()
                        .all(|(key, value)| key == "_meta" || key == "cursor" && value.is_null())
                })
            });
            if valid {
                result(id, crate::external_events_http::catalog())
            } else {
                rpc(id, -32602, "InvalidParams")
            }
        }
        Some("events/subscribe") if identity.client.read_events => {
            match crate::external_events_webhook::subscribe(
                &state,
                &identity,
                request.get("params").cloned().unwrap_or(Value::Null),
            )
            .await
            {
                Ok(value) => result(id, value),
                Err(error) => match error.to_string().as_str() {
                    "external_forbidden" | "external_unauthenticated" => rpc(id, -32024, "Forbidden"),
                    "invalid_arguments" => rpc(id, -32602, "InvalidParams"),
                    "subscription_limit" => rpc(id, -32025, "ResourceExhausted"),
                    "resubscribe_required" => rpc(id, -32026, "ResubscribeRequired"),
                    reason @ ("timeout"
                    | "connection_refused"
                    | "tls_error"
                    | "http_4xx"
                    | "http_5xx"
                    | "http_429"
                    | "challenge_failed"
                    | "challenge_rate_limit") => {
                        let reason = match reason {
                            "http_429" => "http_4xx",
                            "challenge_rate_limit" => "challenge_failed",
                            other => other,
                        };
                        tracing::warn!(target:"hennery_events",failure=reason,lifecycle="verification_failed","Events callback verification failed");
                        private(Json(
                            json!({"jsonrpc":"2.0","id":id,"error":{"code":if profile==crate::external_mcp_profile::Profile::Modern{-32027}else{-32015},"message":"CallbackEndpointError","data":{"reason":reason}}}),
                        ))
                    }
                    _ => rpc(id, -32603, "InternalError"),
                },
            }
        }
        Some("events/unsubscribe") if identity.client.read_events => {
            match crate::external_events_webhook::unsubscribe(
                &state,
                &identity,
                request.get("params").cloned().unwrap_or(Value::Null),
            ) {
                Ok(value) => result(id, value),
                Err(_) => rpc(id, -32602, "InvalidParams"),
            }
        }
        Some("events/stream") if identity.client.read_events => {
            match crate::external_events_http::stream(
                state.clone(),
                identity,
                id.clone(),
                request.get("params").cloned().unwrap_or(Value::Null),
            ) {
                Ok(response) => response,
                Err(error) => match error.to_string().as_str() {
                    "external_forbidden" | "external_unauthenticated" => rpc(id, -32024, "Forbidden"),
                    "unsupported_cursor" => rpc(id, -32026, "Unsupported"),
                    _ => rpc(id, -32602, "InvalidParams"),
                },
            }
        }
        Some("ping") => result(id, json!({})),
        Some("tools/list") => match crate::external_work::granted(&state, &identity) {
            Ok(work) => result(id, json!({"tools":tools(&identity,work)})),
            Err(e) if e.to_string() == "external_unauthenticated" => crate::external_oauth::challenge(&state),
            Err(_) => rpc(id, -32603, "internal_error"),
        },
        Some("tools/call") => {
            let call: Call = match serde_json::from_value(request.get("params").cloned().unwrap_or(Value::Null)) {
                Ok(v) => v,
                Err(_) => return rpc(id, -32602, "invalid_arguments"),
            };
            let work = call.name.starts_with("work_");
            let outcome = if work {
                crate::external_work::invoke(&state, &identity, &call.name, call.arguments)
            } else if crate::external_attachments::handles(&call.name) {
                crate::external_attachments::invoke(&state, &identity, &call.name, call.arguments).await
            } else if crate::external_tools::handles(&call.name) {
                crate::external_tools::invoke(&state, &identity, &call.name, call.arguments).await
            } else if crate::external_usage::handles(&call.name) {
                crate::external_usage::invoke(&state, &identity, call.arguments).await
            } else if crate::external_control::is_control_tool(&call.name) {
                crate::external_control::invoke(&state, &identity, &call.name, call.arguments).await
            } else {
                invoke(&state, &identity, call)
            };
            match outcome {
                Ok(data) => result(
                    id,
                    json!({"content":[{"type":"text","text":serde_json::to_string(&data).expect("JSON value")}],"structuredContent":data,"isError":false}),
                ),
                Err(e) if e.to_string() == "external_unauthenticated" => crate::external_oauth::challenge(&state),
                Err(e) if e.to_string() == "external_forbidden" => crate::external_oauth::insufficient_scope(&state),
                Err(e) if e.to_string() == "external_control_forbidden" => crate::external_oauth::scope_challenge(
                    &state,
                    "hennery:discover hennery:sessions:read hennery:sessions:control",
                ),
                Err(e) if e.to_string() == "external_transcript_forbidden" => crate::external_oauth::scope_challenge(
                    &state,
                    "hennery:discover hennery:sessions:read hennery:sessions:transcript",
                ),
                Err(e) if e.to_string() == "unknown_tool" => rpc(id, -32602, "unknown_tool"),
                Err(e) => {
                    if let Some(refusal) = e.downcast_ref::<crate::external_control_store::LimitRefusal>() {
                        return crate::external_mcp_profile::finish(result(
                            id,
                            json!({"content":[{"type":"text","text":refusal.text}],"structuredContent":{"data":refusal.data},"isError":true}),
                        ),profile).await;
                    }
                    let message = e.to_string();
                    let code = match message.as_str() {
                        code @ ("work_import_manifest"
                        | "work_import_dependency"
                        | "work_import_duplicate"
                        | "work_import_conflict"
                        | "ticket_dependency_cycle"
                        | "invalid_ticket"
                        | "ticket_unchanged"
                        | "edit_unavailable"
                        | "work_decision_conflict"
                        | "work_decision_expired"
                        | "work_manual_gate"
                        | "work_manual_state"
                        | "work_manual_prerequisites"
                        | "work_manual_pending"
                        | "work_manual_runner"
                        | "work_outcome_budget"
                        | "work_draining"
                        | "work_pilot_reserved"
                        | "work_linked_run_requires_operator"
                        | "work_run_unavailable"
                        | "ticket_active"
                        | "effect_uncertain"
                        | "ticket_request_conflict"
                        | "stale_version"
                        | "stale_revision") => code,
                        "invalid_arguments" => "invalid_arguments",
                        "not_found" => "not_found",
                        "result_too_large" => "result_too_large",
                        "invalid_request_key" => "invalid_request_key",
                        "request_key_conflict" => "request_key_conflict",
                        "operation_limit" => "operation_limit",
                        "session_limit" => "session_limit",
                        "session_rate_limit" => "session_rate_limit",
                        "configuration_unavailable" => "configuration_unavailable",
                        "chunk_conflict" => "chunk_conflict",
                        "invalid_offset" => "invalid_offset",
                        "upload_incomplete" => "upload_incomplete",
                        "cwd_unavailable" => "cwd_unavailable",
                        "host_offline" => "host_offline",
                        "timeout" => "timeout",
                        "busy" => "busy",
                        "runtime_unavailable" => "runtime_unavailable",
                        "catalog_stale" => "catalog_stale",
                        "auth_required" => "auth_required",
                        "adapter_failed" => "adapter_failed",
                        "catalog_unavailable" => "catalog_unavailable",
                        "mcp_source_policy_unsupported" => "mcp_source_policy_unsupported",
                        "resync_required" => "resync_required",
                        "index_building" => "index_building",
                        "index_unavailable" => "index_unavailable",
                        _ => return rpc(id, -32603, "internal_error"),
                    };
                    let mut failure = json!({"content":[{"type":"text","text":code}],"isError":true});
                    if work && code != "not_found" {
                        let recovery = match code {
                            "resync_required" => "restart_snapshot",
                            "stale_version" => "work_get_ticket",
                            "stale_revision" => "work_capabilities",
                            "work_decision_conflict" | "work_decision_expired" => "work_get_question",
                            "request_key_conflict" | "ticket_request_conflict" => "check_original_request",
                            "busy" | "work_run_unavailable" | "host_offline" => "retry_same_request",
                            _ => "review_request",
                        };
                        failure["structuredContent"] =
                            json!({"data":{"v":1,"error":{"code":code,"recovery":recovery}}});
                    }
                    result(id, failure)
                }
            }
        }
        _ => rpc(id, -32601, "method_not_found"),
    };
    crate::external_mcp_profile::finish(response, profile).await
}
