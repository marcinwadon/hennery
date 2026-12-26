//! The host WebSocket endpoint (ACP core §3, §5).

use crate::AppState;
use crate::hub::Undo;
use crate::store::{Edge, Ingested, PushEdge, Reconciliation, Store};
use crate::ws_transport::{HostUpgrade, Message, WebSocket};
use axum::Router;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::response::Response;
use axum::routing::get;
use futures::{SinkExt, StreamExt};
use hennery_kernel::lifecycle::LifecycleHooks;
use hennery_kernel::secret::{random_bytes, unix_now};
use hennery_kernel::{client_address::ClientAddress, hosts::HelloCheck, server::AdmissionPermit};
use hennery_proto::frames::{AttachedSession, CollectorFrame, HostFrame, SessionBody};
use hennery_proto::{HELLO_AUTH_HEADER, HELLO_NONCE_HEADER, PROTOCOL_VERSION, protocol_major};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;
use tokio::sync::mpsc;

/// The largest frame or message either end reads (ACP core §11).
pub(crate) const MAX_FRAME: usize = 32 << 20;
const PING_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(45);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

pub fn router(state: AppState) -> Router {
    Router::new().route("/api/hosts/ws", get(upgrade)).with_state(state)
}

/// The upgrade response carries this connection's nonce: the host signs it
/// in `hello` (ACP core §3.5), so a proof is good for one connection only.
async fn upgrade(ws: HostUpgrade, State(state): State<AppState>, address: ClientAddress) -> Response {
    let Some(permit) = state.handshakes.try_acquire(address.effective) else {
        let mut response = crate::api::error(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "host handshake capacity reached",
        );
        response
            .headers_mut()
            .insert("retry-after", HeaderValue::from_static("1"));
        return response;
    };
    let nonce = random_bytes::<32>();
    let mut response = ws.on_upgrade(move |socket| serve(socket, state, nonce, permit));
    response
        .headers_mut()
        .insert(HELLO_AUTH_HEADER, HeaderValue::from_static("1"));
    response.headers_mut().insert(
        HELLO_NONCE_HEADER,
        HeaderValue::from_str(&hex::encode(nonce)).expect("hex is a valid header value"),
    );
    response
}

fn text(frame: &CollectorFrame) -> Message {
    Message::Text(serde_json::to_string(frame).expect("frame serializes").into())
}

async fn serve(mut socket: WebSocket, state: AppState, nonce: [u8; 32], permit: AdmissionPermit) {
    let deadline = tokio::time::Instant::now() + HELLO_TIMEOUT;
    // 1. hello: first frame, authenticated.
    let first = tokio::select! {
        () = state.shutdown.cancelled() => return,
        first = tokio::time::timeout_at(deadline, socket.next()) => first,
    };
    let mut hello = match first {
        Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<HostFrame>(&t).ok(),
        _ => None,
    };
    let mut authenticated_as = None;
    if let Some(HostFrame::Authenticate {
        protocol_version,
        host_id,
        proof,
    }) = hello
    {
        if protocol_major(&protocol_version) != protocol_major(PROTOCOL_VERSION) {
            let _ = socket
                .send(text(&CollectorFrame::HelloError {
                    code: "incompatible".into(),
                    message: "unsupported protocol major".into(),
                }))
                .await;
            return;
        }
        match state.hosts.check_hello(&host_id, &nonce, &protocol_version, &proof) {
            Ok(HelloCheck::Accepted) => {}
            Ok(HelloCheck::Revoked) => {
                let _ = socket
                    .send(text(&CollectorFrame::HelloError {
                        code: "revoked".into(),
                        message: "this host was revoked; pair it again".into(),
                    }))
                    .await;
                return;
            }
            Ok(HelloCheck::BadProof) => {
                tracing::debug!("host authentication refused");
                let _ = socket
                    .send(text(&CollectorFrame::HelloError {
                        code: "bad_proof".into(),
                        message: "unknown host or invalid proof".into(),
                    }))
                    .await;
                return;
            }
            Err(error) => {
                tracing::error!(%error,"checking host authentication failed");
                return;
            }
        }
        socket.get_mut().authenticated();
        authenticated_as = Some((host_id, protocol_version));
        let next = tokio::select! {
            () = state.shutdown.cancelled()=>return,
            next=tokio::time::timeout_at(deadline,socket.next())=>next,
        };
        hello = match next {
            Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<HostFrame>(&t).ok(),
            _ => None,
        };
    }
    let Some(HostFrame::Hello {
        protocol_version,
        host_version,
        host_id,
        proof,
        capabilities,
        mcp_isolation,
        runtime_profiles,
        workspace_roots,
        attached_sessions,
    }) = hello
    else {
        return;
    };
    if authenticated_as
        .as_ref()
        .is_some_and(|(id, version)| *id != host_id || *version != protocol_version)
    {
        return;
    }
    let reject = |code: &str, message: &str| CollectorFrame::HelloError {
        code: code.into(),
        message: message.into(),
    };
    if protocol_major(&protocol_version) != protocol_major(PROTOCOL_VERSION) {
        let _ = socket
            .send(text(&reject("incompatible", "unsupported protocol major")))
            .await;
        return;
    }
    // No peer-selected field is logged before its key is authenticated.
    match state.hosts.check_hello(&host_id, &nonce, &protocol_version, &proof) {
        Ok(HelloCheck::Accepted) => {}
        Ok(HelloCheck::Revoked) => {
            tracing::warn!(%host_id, "revoked host tried to connect");
            let _ = socket
                .send(text(&reject(
                    "revoked",
                    "this host was revoked; pair it again with `hennery host join`",
                )))
                .await;
            return;
        }
        Ok(HelloCheck::BadProof) => {
            tracing::debug!("hello with an unknown host id or an invalid proof");
            let _ = socket
                .send(text(&reject("bad_proof", "unknown host or invalid proof")))
                .await;
            return;
        }
        Err(err) => {
            tracing::error!(error = %err, "checking a hello failed");
            return;
        }
    }
    socket.get_mut().authenticated();
    drop(permit);
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<CollectorFrame>();
    let Some(registration) = state.hub.register_with_profiles(
        &host_id,
        tx.clone(),
        capabilities.clone(),
        mcp_isolation.clone(),
        runtime_profiles,
    ) else {
        let _ = sink
            .send(text(&reject(
                "already_connected",
                "another connection for this host is live",
            )))
            .await;
        return;
    };
    // A new connection may bring other workspace roots (decision 10).
    state.projects.forget(&host_id);
    // A revoke that landed after the proof was checked but before this
    // registration found no connection to close: this one must not live
    // on to reconcile what the revoke parked (kernel spec §4.3).
    if !matches!(state.hosts.is_revoked(&host_id), Ok(false)) {
        state.hub.unregister(&host_id, registration.conn_id);
        let _ = sink
            .send(text(&reject(
                "revoked",
                "this host was revoked; pair it again with `hennery host join`",
            )))
            .await;
        return;
    }

    let mut committed = BTreeMap::new();
    for a in &attached_sessions {
        committed.insert(
            a.session_id.clone(),
            state.store.committed_seq_for_host(&host_id, &a.session_id).unwrap_or(0),
        );
    }
    let ack = CollectorFrame::HelloAck {
        protocol_version: PROTOCOL_VERSION.into(),
        collector_version: env!("CARGO_PKG_VERSION").into(),
        committed,
    };
    let conn_id = registration.conn_id;
    if sink.send(text(&ack)).await.is_err() {
        state.hub.unregister(&host_id, conn_id);
        crate::offline::after_disconnect(&state, host_id, conn_id);
        return;
    }
    if let Err(err) = state
        .hosts
        .record_hello(&host_id, &host_version, &capabilities, unix_now())
    {
        tracing::warn!(%host_id, error = %err, "recording the host's hello failed");
    }
    // For the host list while it is away (plan 8e decision E7).
    if let Err(err) = state.hosts.record_mcp_isolation(&host_id, &mcp_isolation) {
        tracing::warn!(%host_id, error = %err, "recording the host's MCP isolation failed");
    }
    tracing::info!(%host_id, "host connected");

    // 2. writer: frames for this host plus keepalive pings.
    let writer_store = state.store.clone();
    #[cfg(feature = "test-hooks")]
    let dispatch_hold = state.startup_dispatch.clone();
    let startup_supported = capabilities.has(hennery_proto::frames::Capability::PluginContext);
    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.tick().await;
        loop {
            tokio::select! {
                frame = rx.recv() => match frame {
                    Some(mut frame) => {
                        if futures::future::poll_fn(|cx|sink.poll_ready_unpin(cx)).await.is_err(){break}
                        #[cfg(feature = "test-hooks")]
                        if matches!(frame,CollectorFrame::Prompt {..}) {dispatch_hold.hold_if_armed().await;}
                        if writer_store.dispatch_startup(&mut frame,startup_supported,|frame|{
                            sink.start_send_unpin(text(frame)).map_err(anyhow::Error::new)
                        }).is_err(){break}
                        if sink.flush().await.is_err(){break}
                    },
                    None => break,
                },
                _ = ping.tick() => if sink.send(Message::Ping(Default::default())).await.is_err() { break },
            }
        }
    });

    // 3. reader. Requests reach this host only once its resend is complete
    // and reconciled (`mark_ready`).
    let mut reconciled = false;
    // The push edges of facts the host resent before its resend completed:
    // notified once reconciliation is done, if they still hold (10b-i's
    // review, A1). A resent question already withdrawn or answered must not
    // ask the owner. Per session, the latest of each kind that would notify
    // (A6): a later edge that notifies nothing must not hide a "finished".
    // Lost if the connection drops first: a push is not state.
    let mut deferred: HashMap<String, Deferred> = HashMap::new();
    // `close_session` frames the reconciliation loop re-sends by itself
    // (below), outside `Hub::request_for_session`: no waiter is registered
    // for them, so their `request_id` is tracked here instead. A `not_attached`
    // rejection for one still has to close the session collector-side
    // (decision 7): the host no longer has it attached, but the store would
    // otherwise keep it `active` with `close_requested = 1` (until the host's
    // next reconnect reconciles it). Only while the session is still what
    // reconciliation asked to close: the answer can arrive after the operator
    // has resumed it, and must not close that fresh start (final review F1).
    let mut reconcile_closes: HashMap<String, String> = HashMap::new();
    loop {
        // Biased: a kicked connection (a timed-out request, a revoke) reads
        // no further frame, however many are waiting.
        let next = tokio::select! {
            biased;
            _ = state.shutdown.cancelled() => break,
            _ = registration.kicked.cancelled() => break,
            next = tokio::time::timeout(READ_TIMEOUT, stream.next()) => next,
        };
        let msg = match next {
            Ok(Some(Ok(msg))) => msg,
            _ => break,
        };
        let Message::Text(t) = msg else {
            if matches!(msg, Message::Close(_)) {
                break;
            }
            continue;
        };
        let frame = match serde_json::from_str::<HostFrame>(&t) {
            Ok(f) => f,
            // By the error's kind and place only: its text can quote a
            // string of the frame, a token the agent printed say (plan 8e,
            // as plan 8c did on the host).
            Err(err) => {
                tracing::warn!(
                    %host_id,
                    kind = ?err.classify(),
                    line = err.line(),
                    column = err.column(),
                    "ignoring unknown or invalid frame"
                );
                continue;
            }
        };
        match frame {
            HostFrame::Session { session_id, seq, body } => {
                // A host may only write to its own sessions. Acks are
                // cumulative and the host prunes its outbox on ack, so any
                // store error here (lookup or ingest) must drop the
                // connection rather than silently skip the frame: acking a
                // later frame would tell the host this one is safe to
                // discard forever (ACP core §3.3, §5). Its deleted sessions
                // are still its own: `ingest` stores nothing for them, and
                // the frame is acked, so the host prunes it (plan 9a
                // decision 4).
                match state.store.session_host(&session_id) {
                    Ok(Some(owner)) if owner == host_id => {}
                    Ok(_) => {
                        tracing::warn!(%host_id, %session_id, "frame for a session this host does not own");
                        continue;
                    }
                    Err(err) => {
                        tracing::error!(%host_id, %session_id, error = %err, "store lookup failed; dropping connection without acking");
                        break;
                    }
                }
                match state.store.ingest_fact(&session_id, seq, &body) {
                    Ok(Ingested { events: created, edge }) => {
                        // An applied `session_started`, of a start or a
                        // resume: a duplicate or a stale one creates none.
                        let started = created.iter().any(|event| event.kind == "session_started");
                        for event in created {
                            state.hub.publish(event);
                        }
                        // After the commit, and only from here: recovery
                        // and reconciliation never push (ACP core §10).
                        if let Some(edge) = edge {
                            if reconciled {
                                notify(&state, &edge);
                            } else {
                                deferred.entry(session_id.clone()).or_default().keep(edge);
                            }
                        }
                        if started {
                            remember_project(&state, &host_id, &session_id);
                        }
                        match &body {
                            SessionBody::SessionStarted {
                                request_id, indexed, ..
                            } => {
                                // A policy fact rejected by ingest must not resolve
                                // the start waiter and release its first prompt.
                                let legacy = state
                                    .store
                                    .mcp_source_state(&session_id)
                                    .is_ok_and(|state| state.is_none_or(|s| s.requested.is_none()));
                                if started || (legacy && indexed.mcp_source_policy.is_none()) {
                                    state.hub.resolve(conn_id, &session_id, request_id, body.clone());
                                }
                            }
                            SessionBody::TurnStarted { request_id, .. }
                            | SessionBody::ConfigApplied { request_id, .. } => {
                                state.hub.resolve(conn_id, &session_id, request_id, body.clone());
                            }
                            SessionBody::StartFailed {
                                request_id,
                                code,
                                message,
                            } => {
                                state
                                    .hub
                                    .reject_start(conn_id, &session_id, request_id, code.clone(), message.clone());
                            }
                            // Park and close are completed by facts that
                            // name only the session (ACP core §3.2).
                            SessionBody::SessionParked { .. } | SessionBody::SessionClosed => {
                                state.hub.resolve_session(conn_id, &session_id, body.clone());
                                // A deleted session's adapter is gone now:
                                // what an `attached` answer left goes again
                                // (plan 9d O10). Only a tombstone has records.
                                if matches!(body, SessionBody::SessionClosed) {
                                    crate::forget::retry_session(&state, &session_id);
                                }
                            }
                            // `cancel_turn` is completed by its turn's end,
                            // scoped to the session it belongs to (final
                            // review M1): this host already owns
                            // `session_id` (checked above), but that must
                            // not let it complete another session's waiter
                            // by naming that session's turn_id here.
                            SessionBody::TurnEnded { turn_id, .. } => {
                                state.hub.resolve_turn(conn_id, &session_id, turn_id, body.clone());
                            }
                            _ => {}
                        }
                        let _ = tx.send(CollectorFrame::Ack {
                            session_id,
                            ack_seq: seq,
                        });
                    }
                    Err(err) => {
                        tracing::error!(%host_id, error = %err, "ingest failed; dropping connection without acking");
                        break;
                    }
                }
            }
            HostFrame::Error {
                request_id,
                code,
                message,
            } => {
                // A probe of this connection is answered by its rejection;
                // it has nothing to undo (ACP core §3.3).
                if state.hub.probe_rejected(conn_id, &request_id, &code, &message) {
                    continue;
                }
                match state.store.reject_steering(&host_id, &request_id, &code) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(_) => break,
                }
                match state.store.reject_operator_prompt(&host_id, &request_id, &code) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(_) => break,
                }
                match state.store.reject_delegation(&host_id, &request_id) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(_) => break,
                }
                if let Some(session_id) = reconcile_closes.remove(&request_id) {
                    if code == "not_attached" {
                        match state.store.close_after_rejected_reconcile_close(&session_id) {
                            Ok(events) => {
                                for event in events {
                                    state.hub.publish(event);
                                }
                            }
                            Err(err) => {
                                tracing::error!(%host_id, %session_id, error = %err, "closing after a rejected reconcile close failed");
                            }
                        }
                    } else {
                        tracing::warn!(%host_id, %session_id, %code, message = %crate::redact::shown(&message), "reconcile close_session rejected");
                    }
                } else {
                    // Take the waiter first, so no timeout can answer it any
                    // more; undo what the request changed; then answer. The
                    // HTTP answer and the store agree, and the store is
                    // right even when no handler waits (decision 6). If the
                    // undo itself fails, the store no longer matches what
                    // the rejection says: answer delivery-unknown instead of
                    // `Rejected`, and drop the connection so the next
                    // handshake's reconciliation settles it (final review
                    // F1) — never answer `Rejected` and then break.
                    if let Some(rejection) = state.hub.take_rejected(conn_id, &request_id) {
                        let undo_failed = match rejection.undo() {
                            Some(undo) => undo_rejected(&state.store, undo, &code)
                                .err()
                                .map(|err| (undo.clone(), err)),
                            None => None,
                        };
                        match undo_failed {
                            None => rejection.answer(code, message),
                            Some((undo, err)) => {
                                tracing::error!(%host_id, ?undo, error = %err, "undoing a rejected request failed; dropping connection");
                                rejection.delivery_unknown();
                                break;
                            }
                        }
                    } else {
                        // No waiter: an answer (its verdict comes from
                        // `answer_result` or its question's resolution),
                        // or a request whose caller already gave up.
                        tracing::warn!(%host_id, %request_id, %code, message = %crate::redact::shown(&message), "host refused a request nobody waits for");
                    }
                }
            }
            HostFrame::ResendComplete if !reconciled => {
                // A revoke whose wait for this very connection timed out:
                // it is still live and about to reconcile, but nothing it
                // reports must ever reattach what the revoke already
                // parked, or mark it ready (kernel spec §4.3, fix round 1
                // F1 defence in depth). Fail closed if the check errors.
                if !matches!(state.hosts.is_revoked(&host_id), Ok(false)) {
                    tracing::warn!(%host_id, "revoked host reached resend_complete; closing without reconciling");
                    break;
                }
                // Everything the host had in its outbox is ingested: only now
                // is anything still unresolved known to be lost (ACP core
                // §5.1 step 4).
                match state.store.reconcile_host(&host_id, &attached_sessions) {
                    Ok(done) => {
                        let closed =
                            after_reconcile(&state, &host_id, &workspace_roots, done, &tx, &mut reconcile_closes);
                        reconciled = true;
                        if let Err(err) = ready(
                            &state,
                            &host_id,
                            conn_id,
                            &attached_sessions,
                            &closed,
                            &tx,
                            &mut reconcile_closes,
                        ) {
                            tracing::error!(%host_id, error = %err, "reading the answer queue failed; dropping connection");
                            break;
                        }
                        // What deletes left this host to remove (plan 9d
                        // decision 5), now that requests may flow.
                        crate::forget::retry_host(&state, &host_id);
                        for (_, held) in deferred.drain() {
                            if let Some(edge) = held.into_edge(&state) {
                                notify(&state, &edge);
                            }
                        }
                        // Every purged hat, after every reconciled handshake
                        // and for good (plan 9c decision 12, A7), so a host
                        // away for any time still forgets it. A failed read
                        // is retried by the next handshake.
                        match state.hosts.purged_hats() {
                            Ok(hats) => {
                                for hat_id in hats {
                                    let _ = tx.send(CollectorFrame::ForgetHat { hat_id });
                                }
                            }
                            Err(err) => tracing::warn!(%host_id, error = %err, "reading the purged hats failed"),
                        }
                        // A host that can switch its agents is asked where
                        // they stand, and tells of every change from now on
                        // (redesign 2026-12 §9.1).
                        if capabilities.has(hennery_proto::frames::Capability::AgentSwitch) {
                            let _ = tx.send(CollectorFrame::ListAgents {
                                request_id: format!("agents-{conn_id}"),
                            });
                        }
                        tracing::info!(%host_id, "host reconciled");
                    }
                    Err(err) => {
                        tracing::error!(%host_id, error = %err, "reconciliation failed; dropping connection");
                        break;
                    }
                }
            }
            HostFrame::ResendComplete => tracing::warn!(%host_id, "ignoring repeated resend_complete"),
            // Probe replies answer the probe of this connection that they
            // name, if it still waits (ACP core §3.3).
            frame @ (HostFrame::WorkGithubResult { .. }
            | HostFrame::Projects { .. }
            | HostFrame::Catalog { .. }
            | HostFrame::Directory { .. }
            | HostFrame::File { .. }
            | HostFrame::FilesForgotten { .. }
            | HostFrame::WorkspaceResult { .. }
            | HostFrame::ResolvedPath { .. }
            | HostFrame::QuotaRead { .. }
            | HostFrame::SessionForgotten { .. }) => {
                state.hub.probe_reply(&host_id, conn_id, frame);
            }
            // Skill delivery (skills spec §6).
            HostFrame::SkillFetch { id, content_hash } => {
                if let Err(err) = crate::skills_sync::on_fetch(&state.hosts, &state.hub, &host_id, &id, &content_hash) {
                    tracing::warn!(%host_id, error = %err, "answering a skill fetch failed");
                }
            }
            HostFrame::SkillState {
                revision,
                applied,
                failed,
            } => {
                if let Err(err) =
                    crate::skills_sync::on_state(&state.hosts, &host_id, revision, applied, failed, unix_now())
                {
                    tracing::warn!(%host_id, error = %err, "recording a skill state failed");
                }
            }
            // Where the host's agents stand (redesign 2026-12 §9.1): kept
            // for the host list, applied to this connection's isolation and
            // profiles, and handed to the switch that waits for it, if one.
            HostFrame::Agents {
                request_id,
                fixed,
                agents,
            } => {
                if let Err(err) = state.store.record_host_agents(&host_id, fixed, &agents, unix_now()) {
                    tracing::warn!(%host_id, error = %err, "recording the host's agents failed");
                }
                state.hub.update_agents(&host_id, conn_id, &agents);
                let isolation = hennery_proto::frames::AgentIsolation(
                    agents
                        .iter()
                        .filter(|a| a.launchable)
                        .map(|a| (a.agent.clone(), a.mcp_isolation))
                        .collect(),
                );
                if let Err(err) = state.hosts.record_mcp_isolation(&host_id, &isolation) {
                    tracing::warn!(%host_id, error = %err, "recording the host's MCP isolation failed");
                }
                if request_id
                    .as_deref()
                    .is_some_and(|id| state.hub.probe_waiting(conn_id, id))
                {
                    state.hub.probe_reply(
                        &host_id,
                        conn_id,
                        HostFrame::Agents {
                            request_id,
                            fixed,
                            agents,
                        },
                    );
                }
                // The agents are known: read the limits that are stale,
                // once per connection (usage on demand).
                state.quota_reads.on_agents(&state, &host_id, conn_id);
            }
            HostFrame::Hello { .. } | HostFrame::Authenticate { .. } => {
                tracing::warn!(%host_id, "ignoring repeated hello")
            }
        }
    }

    writer.abort();
    state.hub.unregister(&host_id, conn_id);
    tracing::info!(%host_id, "host disconnected");
    // A revoke that gave up waiting for this connection parked the sessions
    // while it could still apply frames. Parking again now that it is gone
    // converges them (the hook is idempotent).
    if repark_if_revoked(&state, &host_id).is_err() {
        // Retried apart, so the offline bookkeeping below is not held up.
        tokio::spawn(retry_repark(state.clone(), host_id.clone()));
    }
    crate::offline::after_disconnect(&state, host_id, conn_id);
}

/// What a committed reconciliation (ACP core §5.1 step 4) sends and records
/// before the host is ready: its events, the host's workspace roots, and a
/// `close_session` for each attached session the operator closed or
/// deleted. The sessions sent one.
pub(crate) fn after_reconcile(
    state: &AppState,
    host_id: &str,
    workspace_roots: &[String],
    done: Reconciliation,
    tx: &mpsc::UnboundedSender<CollectorFrame>,
    reconcile_closes: &mut HashMap<String, String>,
) -> HashSet<String> {
    for event in done.events {
        state.hub.publish(event);
    }
    // Only a reconciled connection's roots are stored (decision 7), before
    // the host is listed as connected with them.
    if let Err(err) = state.hosts.record_workspace_roots(host_id, workspace_roots) {
        tracing::warn!(%host_id, error = %err, "recording the host's workspace roots failed");
    }
    let mut closed = HashSet::new();
    for session_id in done.close {
        send_reconcile_close(tx, reconcile_closes, &session_id);
        closed.insert(session_id);
    }
    closed
}

/// Mark the host ready, then send what waited for that. An error means
/// the answer queue could not be read: the caller drops the connection.
pub(crate) fn ready(
    state: &AppState,
    host_id: &str,
    conn_id: u64,
    attached: &[AttachedSession],
    closed: &HashSet<String>,
    tx: &mpsc::UnboundedSender<CollectorFrame>,
    reconcile_closes: &mut HashMap<String, String>,
) -> anyhow::Result<()> {
    // The read below must stay after `mark_ready`: moved before it, a
    // delete committed between the two is closed by neither side, and no
    // test would notice (plan 9a's whole-branch review).
    state.store.uncertain_steering_for_host(host_id)?;
    state.hub.mark_ready(host_id, conn_id);
    state.store.resend_idle_parking(host_id, &state.hub)?;
    state.store.resend_idle_holds(host_id, &state.hub)?;
    // A skills read that fails must not cost the connection or the closes
    // below; the host gets its manifest on the next skills write or
    // reconnect.
    if let Err(err) = crate::skills_sync::resend_skills(&state.hosts, &state.hub, host_id) {
        tracing::warn!(%host_id, error = %format!("{err:#}"), "cannot send the host its skills");
    }
    // A delete that judged a listed session unattached (this host not ready
    // yet) and committed after the reconciliation: nothing above closed its
    // adapter. Read after `mark_ready`, so a delete committed before this
    // read is found here, and one committed after it finds the host ready
    // and sends the close itself (`api::finish_delete`). Both may: the
    // second is answered `not_attached`, which changes nothing on a
    // tombstone (plan 9a decision 4). If the read fails, the next
    // reconnect's reconciliation closes it.
    let listed: Vec<&str> = attached
        .iter()
        .map(|a| a.session_id.as_str())
        .filter(|id| !closed.contains(*id))
        .collect();
    match state.store.tombstones_of(host_id, &listed) {
        Ok(deleted) => {
            for session_id in deleted {
                send_reconcile_close(tx, reconcile_closes, &session_id);
            }
        }
        Err(err) => {
            tracing::warn!(%host_id, error = %err, "checking for sessions deleted during reconciliation failed");
        }
    }
    // The answer queue (ACP core §5.1 step 4), after the reconciliation
    // cancelled what a restart lost, and after `mark_ready`: an answer
    // submitted meanwhile is either read here or sent by its own handler
    // (or both; the host dedupes by pending id).
    for frame in state.store.answers_to_send(host_id)? {
        let (session, pending) = match &frame {
            CollectorFrame::AnswerPermission {
                session_id, pending_id, ..
            }
            | CollectorFrame::AnswerElicitation {
                session_id, pending_id, ..
            } => (session_id.clone(), pending_id.clone()),
            _ => continue,
        };
        state.store.deliver_answer_if_current(&session, &pending, || {
            let _ = tx.send(frame);
        })?;
    }
    Ok(())
}

/// A `close_session` the connection itself sends, tracked by its request
/// id (see `reconcile_closes` in `serve`).
fn send_reconcile_close(
    tx: &mpsc::UnboundedSender<CollectorFrame>,
    reconcile_closes: &mut HashMap<String, String>,
    session_id: &str,
) {
    let request_id = uuid::Uuid::now_v7().to_string();
    reconcile_closes.insert(request_id.clone(), session_id.to_string());
    let _ = tx.send(CollectorFrame::CloseSession {
        request_id,
        session_id: session_id.to_string(),
    });
}

/// The pauses before each retry of a re-park whose check or park failed.
const REPARK_RETRIES: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(5),
];

/// Park a revoked host's sessions again. An error is not taken to mean "not
/// revoked": the caller retries it.
fn repark_if_revoked(state: &AppState, host_id: &str) -> anyhow::Result<()> {
    if state.hosts.is_revoked(host_id)? {
        state.on_host_revoked(host_id)?;
    }
    Ok(())
}

/// Retry `repark_if_revoked`, bounded by `REPARK_RETRIES`. Once they are
/// spent, say what converges the sessions instead: a repeated revoke parks
/// them again.
async fn retry_repark(state: AppState, host_id: String) {
    for pause in REPARK_RETRIES {
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = state.shutdown.cancelled() => return,
        }
        match repark_if_revoked(&state, &host_id) {
            Ok(()) => return,
            Err(err) => {
                tracing::warn!(%host_id, error = %err, "re-parking a disconnected host's sessions failed; retrying")
            }
        }
    }
    tracing::error!(
        %host_id,
        "could not check whether a disconnected host was revoked, or park its sessions; \
         if it was revoked, revoke it again (DELETE /api/hosts/{host_id}) to park them"
    );
}

/// Notify the owner of `edge`, which a host fact crossed, if it notifies
/// (`notify::notice_for`). Queued, never waited on.
fn notify(state: &AppState, edge: &Edge) {
    if let Err(error) = state.store.route_push_edge(edge, &state.push) {
        tracing::warn!(code=%crate::session_tools::error_code(&error), "push routing deferred");
    }
}

/// A session's edges deferred during a resend (A1, A6): its latest question
/// (one that blocked a turn, or one asked outside a turn), and its latest
/// turn end that notifies.
#[derive(Default)]
struct Deferred {
    /// The latest question: one that blocked a turn, or one asked outside a
    /// turn.
    asked: Option<Edge>,
    ended: Option<Edge>,
}

impl Deferred {
    /// Keep `edge` if it would notify; an edge that notifies nothing
    /// replaces nothing.
    fn keep(&mut self, edge: Edge) {
        if crate::notify::notice_for(&edge.kind, &edge.session).is_none() {
            return;
        }
        match edge.kind {
            PushEdge::Blocked { .. } | PushEdge::QuestionOutsideTurn { .. } => self.asked = Some(edge),
            PushEdge::TurnEnded(_) => self.ended = Some(edge),
        }
    }

    /// What to notify once reconciled: the question if it still holds (one
    /// that blocked a turn: still open and the turn still blocked,
    /// `Store::still_blocked_on`; one outside a turn: still open,
    /// `Store::still_open`), else the turn's end. A failed read is logged
    /// and counts as not holding: a push is not state.
    fn into_edge(self, state: &AppState) -> Option<Edge> {
        if let Some(edge) = self.asked {
            let id = &edge.session.id;
            let held = match &edge.kind {
                PushEdge::Blocked { pending_id, .. } => state.store.still_blocked_on(id, pending_id),
                PushEdge::QuestionOutsideTurn { pending_id, .. } => state.store.still_open(id, pending_id),
                PushEdge::TurnEnded(_) => unreachable!("`keep` files only questions here"),
            };
            let holds = held.unwrap_or_else(|err| {
                tracing::warn!(session_id = %edge.session.id, error = %err, "deferred push dropped: store unreadable");
                false
            });
            if holds {
                return Some(edge);
            }
        }
        self.ended
    }
}

/// Remember the cwd of a session that just started or resumed as one of its
/// host's recent projects, under the session's hat (kernel spec §5.3; plan
/// 6c decision 11). Only a canonical cwd: a start stores the cwd as its
/// host resolved it (plan 5c), but a session from before that stored what
/// the client sent. Recents are not state: a failure is logged, and the
/// fact is acked as usual.
fn remember_project(state: &AppState, host_id: &str, session_id: &str) {
    // Under the hat the session belongs to, as stored at its start (plan
    // 6c's A3 iii), not what its cwd resolves to now: a recent is where
    // that hat's sessions ran.
    let (cwd, hat_id) = match state.store.find_session(session_id) {
        Ok(Some(row)) => (row.cwd, row.hat_id),
        Ok(None) => return,
        Err(err) => {
            tracing::warn!(%host_id, %session_id, error = %err, "reading a started session's cwd failed");
            return;
        }
    };
    if !hennery_kernel::hats::is_canonical(&cwd) {
        tracing::debug!(%host_id, %session_id, "not remembering a cwd that is not canonical");
        return;
    }
    // A session from before hats that got none (plan 5c decision 1).
    if hat_id.is_empty() {
        tracing::debug!(%host_id, %session_id, "not remembering the cwd of a session with no hat");
        return;
    }
    match state.hosts.remember(host_id, &hat_id, &cwd, unix_now()) {
        Ok(true) => {}
        Ok(false) => tracing::debug!(%host_id, %session_id, "not remembering a cwd that cannot be shown"),
        Err(err) => tracing::warn!(%host_id, %session_id, error = %err, "remembering a recent project failed"),
    }
}

/// Revert what a request the host rejected changed in the store: a start or
/// resume fails with the host's code, a prompt's turn is removed.
fn undo_rejected(store: &Store, undo: &Undo, code: &str) -> anyhow::Result<()> {
    match undo {
        Undo::Start { session_id } => store.mark_failed_if_starting(session_id, code),
        Undo::Prompt { session_id, turn_id } => store.abandon_turn(session_id, turn_id),
    }
}

#[cfg(test)]
mod tests {
    use hennery_proto::frames::{AgentIsolation, Capabilities, Capability};

    #[test]
    fn park_hold_app_state_binds_immediate_pin_publication_without_a_worker() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let state = AppState::new(
            crate::store::Store::open(&db).unwrap(),
            hennery_kernel::hosts::Hosts::open(&db).unwrap(),
            hennery_kernel::operator::Operator::open(&db).unwrap(),
        );
        state
            .store
            .create_session("s", "host", "fake", "/project", "hat", None)
            .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let registration = state
            .hub
            .register(
                "host",
                tx,
                Capabilities(vec![Capability::IdleHold]),
                AgentIsolation::default(),
            )
            .unwrap();
        state.hub.mark_ready("host", registration.conn_id);
        state.store.set_idle_pin("s", true).unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            CollectorFrame::SetIdleHold {
                session_id: "s".into(),
                held: true
            }
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn park_hold_ready_restores_pins_changed_while_disconnected_including_release() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let state = AppState::new(
            crate::store::Store::open(&db).unwrap(),
            hennery_kernel::hosts::Hosts::open(&db).unwrap(),
            hennery_kernel::operator::Operator::open(&db).unwrap(),
        );
        state
            .store
            .create_session("s", "host", "fake", "/project", "hat", None)
            .unwrap();
        for pinned in [true, false] {
            // No routable connection can see this mutation. Its ordinary
            // dirty flush is consumed; ready must restore a fresh snapshot.
            state.store.set_idle_pin("s", pinned).unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let registration = state
                .hub
                .register(
                    "host",
                    tx.clone(),
                    Capabilities(vec![Capability::IdleHold]),
                    AgentIsolation::default(),
                )
                .unwrap();
            ready(
                &state,
                "host",
                registration.conn_id,
                &[],
                &HashSet::new(),
                &tx,
                &mut HashMap::new(),
            )
            .unwrap();
            assert_eq!(
                rx.try_recv().unwrap(),
                CollectorFrame::SetIdleHold {
                    session_id: "s".into(),
                    held: pinned
                }
            );
            assert!(rx.try_recv().is_err());
            state.hub.unregister("host", registration.conn_id);
        }
    }

    #[tokio::test]
    async fn park_hold_worker_recovers_external_committed_invalidations() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let state = AppState::new(
            crate::store::Store::open(&db).unwrap(),
            hennery_kernel::hosts::Hosts::open(&db).unwrap(),
            hennery_kernel::operator::Operator::open(&db).unwrap(),
        );
        state
            .store
            .create_session("s", "host", "fake", "/project", "hat", None)
            .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let registration = state
            .hub
            .register(
                "host",
                tx,
                Capabilities(vec![Capability::IdleHold]),
                AgentIsolation::default(),
            )
            .unwrap();
        state.hub.mark_ready("host", registration.conn_id);
        // An external component committed through its own coordinated writer.
        // No Store guard exists to publish this transition at that boundary.
        hennery_kernel::db::open(&db)
            .unwrap()
            .execute(
                "UPDATE sessions SET idle_pinned=1 WHERE owner_id=?1 AND id='s'",
                [state.store.owner_id()],
            )
            .unwrap();
        crate::delegation_worker::after_startup(&state);
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await;
        state.shutdown.cancel();
        assert_eq!(
            frame.unwrap().unwrap(),
            CollectorFrame::SetIdleHold {
                session_id: "s".into(),
                held: true
            }
        );
    }
    use super::*;
    use crate::store::EdgeSession;
    use hennery_proto::frames::TurnOutcome;

    fn ended(outcome: TurnOutcome) -> Edge {
        Edge {
            source_event_id: 0,
            kind: PushEdge::TurnEnded(outcome),
            session: EdgeSession {
                id: "s1".into(),
                hat_id: "hat-1".into(),
                title: None,
                cwd: "/p".into(),
            },
        }
    }

    /// A6: a later turn end that notifies nothing (cancelled, interrupted)
    /// does not replace one that does.
    #[test]
    fn a_quiet_turn_end_does_not_replace_a_finished_one() {
        let mut held = Deferred::default();
        held.keep(ended(TurnOutcome::Completed));
        held.keep(ended(TurnOutcome::Cancelled));
        held.keep(ended(TurnOutcome::Interrupted));
        assert_eq!(
            held.ended.map(|e| e.kind),
            Some(PushEdge::TurnEnded(TurnOutcome::Completed))
        );
    }
}
