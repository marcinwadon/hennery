//! D2 handlers accept only the verified caller and one canonical typed request.
use crate::{
    AppState,
    delegation_runtime::{checked_cwd, config_offered},
    tool_args::{ToolCall, decode_tool},
};
use anyhow::{Result, ensure};
use hennery_gateway::identity::SessionIdentity;
use hennery_proto::{
    delegation_host::{CatalogFreshness, HostCatalog, SecurityClassification},
    delegation_status::{CapabilitiesResult, DelegationLimits},
    frames::Capability,
    rest::AnswerRequest,
};
use serde_json::Value;

pub(crate) fn unknown_catalog(agent: String) -> HostCatalog {
    HostCatalog {
        saved_at: None,
        agent,
        adapter_revision: String::new(),
        config_options: vec![],
        defaults: Default::default(),
        security: SecurityClassification {
            known: false,
            axes: Default::default(),
        },
        freshness: CatalogFreshness::Unknown,
    }
}
pub async fn execute(
    state: &AppState,
    identity: &SessionIdentity,
    revision: i64,
    name: &str,
    args: Value,
) -> Result<Value> {
    let call = decode_tool(name, &args)?;
    let standalone = matches!(call, ToolCall::Create(_));
    let digest = call.request_digest();
    let caller = state
        .store
        .session_tool_context(identity, revision, true)?
        .ok_or_else(|| anyhow::anyhow!("session_starting"))?;
    if let ToolCall::CreationStatus(args) = &call {
        return state.store.standalone_status(identity, revision, &args.operation_key);
    }
    if let Some(key) = call.operation_key().filter(|_| !matches!(call, ToolCall::Status(_))) {
        if standalone {
            if let Some(receipt) = state.store.standalone_retry(identity, revision, key, &digest)? {
                return Ok(receipt);
            }
        } else if let Some(receipt) = state.store.delegation_retry(identity, revision, key, &digest)? {
            return Ok(serde_json::to_value(receipt)?);
        }
    }
    match call {
        ToolCall::CreationStatus(_) => unreachable!("handled above"),
        ToolCall::Capabilities(args) => {
            let cwd = checked_cwd(
                state,
                caller.host_id(),
                caller.hat_id(),
                args.cwd.as_deref().unwrap_or(caller.canonical_cwd()),
            )
            .await?;
            let runtimes = state.hub.runtime_ids(caller.host_id());
            if let Some(agent) = &args.agent {
                ensure!(runtimes.contains(agent), "runtime_unavailable");
            }
            let mut catalogs = Vec::new();
            for agent in runtimes
                .iter()
                .filter(|agent| args.agent.as_ref().is_none_or(|a| a == *agent))
            {
                catalogs.push(
                    state
                        .catalogs
                        .get(state, caller.host_id(), caller.hat_id(), &cwd, agent)
                        .await
                        .unwrap_or_else(|_| unknown_catalog(agent.clone()))
                        .into(),
                );
            }
            let limits = state.store.delegation_limits()?;
            Ok(serde_json::to_value(CapabilitiesResult {
                runtimes,
                catalogs,
                cwd,
                limits: DelegationLimits {
                    children: limits.children,
                    starts_per_operator_epoch: limits.starts_per_operator_epoch,
                    automatic_wakes_per_operator_epoch: limits.automatic_wakes_per_operator_epoch,
                    queued_prompts: 32,
                    queued_bytes: 1024 * 1024,
                    message_bytes: 65536,
                },
            })?)
        }
        ToolCall::Spawn(mut args) | ToolCall::Create(mut args) => {
            state.store.precheck_spawn(identity, revision, None)?;
            ensure!(
                state.hub.has_capability(caller.host_id(), Capability::DelegationConfig),
                "session_tools_unavailable"
            );
            if standalone {
                ensure!(
                    state.hub.has_capability(caller.host_id(), Capability::OperatorResume),
                    "session_tools_unavailable"
                );
            }
            let agent = args.agent.as_deref().unwrap_or(caller.agent());
            ensure!(
                state.hub.runtime_ids(caller.host_id()).contains(&agent.to_string()),
                "runtime_unavailable"
            );
            let mut cwd = checked_cwd(state, caller.host_id(), caller.hat_id(), &args.cwd).await?;
            if let Some(base) = args.worktree_base.clone() {
                cwd = crate::workspaces::provision(
                    state,
                    crate::workspaces::CreateRequest {
                        id: {
                            use sha2::Digest;
                            Some(hex::encode(sha2::Sha256::digest(format!(
                                "{}:{}:{}",
                                caller.session_id(),
                                args.operation_key,
                                digest
                            ))))
                        },
                        host_id: caller.host_id().to_owned(),
                        cwd,
                        base,
                        files: vec![],
                        command: None,
                    },
                    false,
                )
                .await?;
                cwd = checked_cwd(state, caller.host_id(), caller.hat_id(), &cwd).await?;
            }
            state.store.precheck_spawn(identity, revision, Some(&cwd))?;
            // Reserve admission before discovery so this fresh result can also
            // authorize the first attach without another disposable process.
            let operation = uuid::Uuid::now_v7().to_string();
            let catalog = state
                .catalogs
                .get_for_spawn(state, caller.host_id(), caller.hat_id(), &cwd, agent)
                .await?;
            let parent = state.store.find_session(caller.session_id())?;
            if let Some(parent) = parent.filter(|_| !standalone) {
                if args.config.model.is_none() && agent == caller.agent() {
                    args.config.model = parent.config.model;
                }
                if args.config.mode.is_none() {
                    let inherited = if agent == caller.agent() {
                        parent.config.mode
                    } else if matches!(
                        parent.config.mode.as_deref(),
                        Some("bypassPermissions" | "agent-full-access")
                    ) {
                        // Profiles are fixed by the authenticated connection's hello.
                        // Inheritance must not start another disposable adapter.
                        crate::delegation_runtime::cross_runtime_mode(
                            state.hub.runtime_profile(caller.host_id(), caller.agent()),
                            state.hub.runtime_profile(caller.host_id(), agent),
                            parent.config.mode.as_deref(),
                        )
                        .map(str::to_owned)
                    } else {
                        None
                    };
                    args.config.mode = inherited.filter(|mode| {
                        config_offered(
                            &catalog,
                            &hennery_proto::frames::SessionConfig {
                                mode: Some(mode.clone()),
                                ..Default::default()
                            },
                        )
                    });
                }
            }
            if let Some(defaults) = state.hosts.effective_session_defaults(caller.hat_id(), agent)? {
                if standalone {
                    crate::api::fill_defaults(
                        &mut args.config,
                        crate::api::offered_defaults(&catalog, defaults),
                        false,
                    );
                } else {
                    // Child model/mode inheritance and catalog axes stay independent
                    // of launcher defaults; ACP protocol follows the target hat/agent.
                    args.config.protocol = defaults.protocol;
                }
            }
            let required = crate::delegation_runtime::launch_configuration(&catalog, &args.config);
            ensure!(config_offered(&catalog, &required), "configuration_unavailable");
            let mcp = crate::api::mcp_context(state, caller.host_id(), agent)?;
            let launch = crate::delegation_queue::DelegatedLaunch {
                key: &args.operation_key,
                agent,
                cwd: &cwd,
                brief: &args.brief,
                name: args.name.as_deref(),
                config: &required,
                mcp,
            };
            if standalone {
                state
                    .store
                    .queue_standalone_admitted(identity, revision, &digest, &launch, &operation)?;
                return state.store.standalone_status(identity, revision, &args.operation_key);
            }
            Ok(serde_json::to_value(state.store.queue_spawn_admitted(
                identity,
                revision,
                &digest,
                &crate::delegation_queue::DelegatedLaunch {
                    key: &args.operation_key,
                    agent,
                    cwd: &cwd,
                    brief: &args.brief,
                    name: args.name.as_deref(),
                    config: &required,
                    mcp,
                },
                &operation,
            )?)?)
        }
        ToolCall::Send(args) => Ok(serde_json::to_value(state.store.queue_followup(
            identity,
            revision,
            &args.operation_key,
            &digest,
            &args.child_id,
            &args.text,
        )?)?),
        ToolCall::Answer(args) => {
            let answer = AnswerRequest::Elicitation {
                action: args.action,
                content: args.content,
            };
            Ok(serde_json::to_value(
                state
                    .store
                    .queue_ordinary_answer_async(
                        identity,
                        revision,
                        &digest,
                        &crate::delegation_control::DelegatedAnswer {
                            key: &args.operation_key,
                            child: &args.child_id,
                            pending: &args.pending_id,
                            answer: &answer,
                        },
                        &state.hub,
                    )
                    .await?,
            )?)
        }
        ToolCall::Status(args) => Ok(serde_json::to_value(state.store.child_status(
            identity,
            revision,
            &args.child_id,
            args.operation_key.as_deref(),
        )?)?),
        ToolCall::List(args) => Ok(serde_json::to_value(state.store.child_work_list(
            identity,
            revision,
            args.cursor.as_deref(),
            args.limit.unwrap_or(25),
        )?)?),
        ToolCall::Close(args) => Ok(serde_json::to_value(state.store.queue_child_close_with_archive(
            identity,
            revision,
            &args.operation_key,
            &digest,
            &args.child_id,
            args.archive,
            &state.hub,
        )?)?),
        ToolCall::Archive(args) => Ok(serde_json::to_value(state.store.archive_child(
            identity,
            revision,
            &args.operation_key,
            &digest,
            &args.child_id,
            &state.hub,
        )?)?),
    }
}
pub fn error_code(error: &anyhow::Error) -> &'static str {
    const CODES: &[&str] = &[
        "notifications_disabled",
        "scheduling_disabled",
        "schedule_limit",
        "schedule_time",
        "schedule_time_format",
        "schedule_text",
        "scheduled_turn_gone",
        "empty_prompt",
        "ticket_conflict",
        "ticket_request_conflict",
        "work_decision_conflict",
        "work_decision_expired",
        "work_import_conflict",
        "work_import_dependency",
        "work_import_duplicate",
        "work_import_manifest",
        "work_runner_revision",
        "work_manual_gate",
        "work_manual_state",
        "work_draining",
        "work_pilot_reserved",
        "work_manual_prerequisites",
        "work_manual_pending",
        "work_manual_runner",
        "ticket_active",
        "effect_uncertain",
        "source_hat",
        "ticket_dependency_cycle",
        "ticket_not_found",
        "invalid_ticket",
        "ticket_evidence_required",
        "ticket_result_unavailable",
        "ticket_children_open",
        "work_assignment_changed",
        "work_effect_unresolved",
        "work_request_text",
        "work_request_url",
        "work_finish_check",
        "work_source_uncertain",
        "invalid_intake",
        "source_unavailable",
        "observer_unavailable",
        "source_conflict",
        "version_conflict",
        "work_proposal_limit",
        "files_unsupported",
        "file_unavailable",
        "file_too_large",
        "artifact_revision_conflict",
        "request_conflict",
        "session_changed",
        "session_not_closed",
        "host_offline",
        crate::mcp_source::UNSUPPORTED,
        crate::api::HOOK_SETS_UNSUPPORTED,
        "not_found",
        "operation_conflict",
        "operator_required",
        "queue_full",
        "child_limit",
        "start_budget",
        "generation_limit",
        "session_starting",
        "runtime_unavailable",
        "agent_has_no_record",
        "configuration_unavailable",
        "session_tools_unavailable",
        "catalog_unavailable",
        "catalog_stale",
        "catalog_busy",
        "cwd_unavailable",
        "busy",
        "timeout",
        "adapter_failed",
        "auth_required",
        "host_offline",
        "invalid_cwd",
        "not_open",
        "already_answered",
        "invalid_arguments",
        "schema_changed",
        "invalid_cursor",
        "resync_required",
        "index_building",
        "index_unavailable",
        "response_too_large",
        "peer_message_budget",
        "peer_access_changed",
        "queue_unavailable",
        "invalid_request_key",
        "request_key_conflict",
    ];
    let message = error.to_string();
    CODES
        .iter()
        .copied()
        .find(|code| *code == message)
        .unwrap_or("invalid_arguments")
}

/// Expose only deliberate, bounded argument guidance; never raw store errors or
/// submitted content. These remain MCP tool results so a parent can retry.
pub fn error_message(error: &anyhow::Error) -> String {
    let runtime_reason = match error_code(error) {
        "notifications_disabled" => {
            Some("agent notifications are disabled for this hat; the operator can enable them in notification settings")
        }
        "scheduling_disabled" => Some(
            "this session may not schedule its own turns; the operator can allow it in the hat's settings, except for child and Work sessions",
        ),
        "schedule_limit" => Some("5 turns already wait in this session; cancel one first"),
        "schedule_time" => Some("choose a time from 1 minute to 30 days ahead"),
        "schedule_time_format" => Some("give either in_minutes or at, an RFC 3339 time with a UTC offset"),
        "schedule_text" => Some("the prompt takes at most 16 KiB of text"),
        "empty_prompt" => Some("write what the scheduled turn should do"),
        "scheduled_turn_gone" => Some("no such turn waits in this session; it has started or was cancelled"),
        "work_finish_check" => Some(
            "Read work_current. A protected PR requires the current observed_head and one live check per generation. If consumed, wait for a new attempt. Ask the operator about changed scope, revoked or expired access.",
        ),
        "work_source_uncertain" => Some(
            "Verify source access and ownership before starting a non-repeatable effect. Schedule a work_report wait or ask the operator.",
        ),
        "work_request_text" => {
            Some("Capture requires a current operator turn with a text request of at most 32768 bytes.")
        }
        "work_request_url" => Some("Use the exact source URL in the current operator request."),
        "work_runner_revision" => Some("Read the latest runner revision with work_config_read and retry."),
        "work_manual_gate" => Some("A manual GO gate requires the operator's Approve GO action."),
        "work_draining" => Some("Work admission paused for maintenance."),
        "work_pilot_reserved" => Some("Review and stop the active plan before manual admission."),
        "work_manual_state" => Some("Request a manual run for a paused or queued ticket."),
        "work_manual_prerequisites" => {
            Some("Review prerequisites, parent state, and external handoffs before retrying.")
        }
        "work_manual_pending" => {
            Some("This ticket already has a manual run request. Read its attempts before retrying.")
        }
        "work_manual_runner" => Some("Configure the project's host, agent, and folder before requesting a run."),
        "ticket_active" => {
            Some("Wait for the existing attempt to finish or explicitly stop it before requesting a new run.")
        }
        "effect_uncertain" => Some("Review and resolve the previous external action before requesting a new run."),
        "source_hat" => Some("The project's runner folder must resolve to this hat."),
        "work_import_manifest" => Some("Provide 1 to 128 tickets with stable external keys and paused initial status."),
        "work_import_duplicate" => Some("Remove duplicate ticket keys or repeated dependencies."),
        "work_import_dependency" => Some("A dependency is missing from this project and the supplied manifest."),
        "work_import_conflict" => Some("An import key already belongs to a different definition or a deleted ticket."),
        "ticket_dependency_cycle" => Some("Resolve the dependency cycle before retrying."),
        "work_effect_unresolved" => {
            Some("Resolve the previous operation with verified evidence or ask the operator before continuing.")
        }
        "work_assignment_changed" => {
            Some("This session has no current assignment for this action. Stop and re-read work_current.")
        }
        "ticket_result_unavailable" => Some(
            "Deliver readable text or a same-hat artifact revision. For an external result, wait for a current GitHub observation or ask the operator to open the result and confirm completion on the ticket.",
        ),
        "ticket_conflict" => Some("Re-read work_current and apply the change to its current version."),
        "work_decision_conflict" => Some("Read the current ordinary question with work_get_question before answering."),
        "work_decision_expired" => Some("The delegated question expired. Review it in Work."),
        "source_unavailable" => {
            Some("The source could not be verified. Recheck access and retry with the same request key.")
        }
        "source_conflict" => Some(
            "The source is already claimed or its configured finish or authority is ambiguous. Ask the operator to resolve it.",
        ),
        "auth_required" => {
            Some("the selected runtime is not signed in on the parent’s host; sign in there and retry this child spawn")
        }
        "host_offline" => Some("the parent’s host is offline; reconnect it and retry this child spawn"),
        "runtime_unavailable" => Some("the selected runtime is unavailable on the parent’s host"),
        "agent_has_no_record" => Some("the runtime has no record of this parked session; start a new child session"),
        "adapter_failed" => Some(
            "the selected runtime’s adapter failed to provide a catalog; check the runtime on the parent’s host and retry",
        ),
        "catalog_unavailable" | "catalog_stale" => Some(
            "a fresh catalog is unavailable for the selected runtime on the parent’s host; retry when it is available",
        ),
        "configuration_unavailable" => Some(
            "the selected runtime’s fresh catalog does not offer the requested configuration; read session_capabilities and choose offered values",
        ),
        "timeout" => Some("the selected runtime’s catalog probe timed out on the parent’s host; retry"),
        "busy" => Some("the parent’s host is busy probing runtime catalogs; retry shortly"),
        "cwd_unavailable" => Some("the working directory is unavailable for the selected runtime on the parent’s host"),
        _ => None,
    };
    if let Some(reason) = runtime_reason {
        return reason.into();
    }
    if error.to_string() == "schema_changed" {
        return "the form changed during validation; read session_status and submit an answer matching the current requestedSchema".into();
    }
    if let Some(error) = error.downcast_ref::<crate::delegation_form::InvalidContent>() {
        return error.to_string();
    }
    if matches!(
        error.downcast_ref::<crate::tool_args::ToolArgsError>(),
        Some(crate::tool_args::ToolArgsError::InvalidAnswerContent)
    ) {
        return error.to_string();
    }
    "the session operation was refused".into()
}
