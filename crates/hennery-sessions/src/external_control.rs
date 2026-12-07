//! Scoped external orchestration. Durable admission outlives the HTTP caller.
use crate::{AppState, external_clients::ExternalIdentity, hub::RequestError};
use anyhow::{Result, ensure};
use axum::response::Response;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hennery_proto::{
    frames::{SessionBody, SessionConfig},
    plugin::InputOrigin,
    rest::{PromptRequest, StartSessionRequest},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::Duration,
};
use tokio::sync::Semaphore;

#[derive(Clone, Debug)]
pub(crate) struct Command {
    pub operation_id: String,
    pub client_id: String,
    pub revision: i64,
    pub tool: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub resolved_prompt: Option<ResolvedPrompt>,
}
#[derive(Clone, Debug)]
pub(crate) struct ResolvedPrompt {
    pub host: String,
    pub cwd: String,
    pub root: String,
    pub hat: String,
}
impl Command {
    /// `inbox_worker` is read fresh from the client's current grant, not
    /// cached at admission time: the marker is a classification label, not
    /// a capability, so a later operator change takes effect immediately.
    pub fn origin(&self, conn: &rusqlite::Connection, owner: &str) -> InputOrigin {
        InputOrigin::ExternalClient {
            client_id: self.client_id.clone(),
            operation_id: self.operation_id.clone(),
            inbox_worker: crate::external_clients::record(conn, owner, &self.client_id)
                .ok()
                .flatten()
                .is_some_and(|client| client.inbox_worker),
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Receipt {
    pub operation_id: String,
    pub request_key_hash: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub state: String,
    pub code: Option<String>,
    pub result: Option<Value>,
    pub outcome: Option<String>,
}
pub(crate) struct Runtime {
    started: AtomicBool,
    flights: Mutex<HashSet<String>>,
    permits: Arc<Semaphore>,
    pub(crate) reads: Arc<Semaphore>,
    pub(crate) answer_connections: Mutex<HashMap<String, u64>>,
}
impl Default for Runtime {
    fn default() -> Self {
        Self {
            started: AtomicBool::new(false),
            flights: Mutex::default(),
            permits: Arc::new(Semaphore::new(4)),
            reads: Arc::new(Semaphore::new(4)),
            answer_connections: Mutex::default(),
        }
    }
}
struct Flight {
    runtime: Arc<Runtime>,
    id: String,
}
impl Drop for Flight {
    fn drop(&mut self) {
        self.runtime
            .flights
            .lock()
            .expect("external operations")
            .remove(&self.id);
    }
}

/// Poll exactly the synchronous request admission/handoff while holding the
/// database gate, then release it before waiting for the host's fact. This is
/// the same gate used by consent revocation, hats and session transitions.
pub(crate) async fn guarded_request<F>(
    state: &AppState,
    command: Option<&Command>,
    transition: &str,
    request: &str,
    future: F,
) -> std::result::Result<SessionBody, RequestError>
where
    F: Future<Output = std::result::Result<SessionBody, RequestError>>,
{
    let Some(command) = command else { return future.await };
    let mut future = Box::pin(future);
    let mut polled = false;
    let first = std::future::poll_fn(|cx| {
        let conn = state.store.conn();
        let checked = (|| -> Result<()> {
            state.store.external_handoff_in(&conn, command, transition)?;
            state.store.external_request_in(&conn, command, request)
        })();
        Poll::Ready(match checked {
            Ok(()) => {
                polled = true;
                future.as_mut().poll(cx)
            }
            Err(error) => Poll::Ready(Err(RequestError::Rejected {
                code: error_code(&error),
                message: "external command authority changed".into(),
            })),
        })
    })
    .await;
    if !polled && let Err(error) = state.store.external_unsent(command, transition) {
        tracing::error!(%error, "external unsent transition cleanup failed");
    }
    match first {
        Poll::Ready(value) => value,
        Poll::Pending => future.await,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    request_key: String,
    host_id: String,
    cwd: String,
    agent: String,
    #[serde(default)]
    config: SessionConfig,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloneSession {
    request_key: String,
    source_session_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Prompt {
    request_key: String,
    session_id: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    attachments: Vec<String>,
    #[serde(default, rename = "delivery")]
    _delivery: Delivery,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    #[default]
    Auto,
    Queue,
}
impl Prompt {
    pub(super) fn content(
        &self,
        conn: &rusqlite::Connection,
        store: &crate::store::Store,
        command: &Command,
    ) -> Result<Vec<Value>> {
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(json!({"type":"text","text":self.text}));
        }
        content.extend(crate::external_attachments::prompt_images_in(
            conn,
            store,
            command,
            &self.attachments,
        )?);
        Ok(content)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lifecycle {
    request_key: String,
    session_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    request_key: String,
    session_id: String,
    turn_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    operation_id: Option<String>,
    request_key: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    operation_id: String,
    #[serde(default = "wait_default")]
    timeout_ms: u64,
}
fn wait_default() -> u64 {
    1000
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Read {
    session_id: String,
    item_id: Option<String>,
    offset: Option<usize>,
    version: Option<i64>,
    before_turn: Option<String>,
    cursor: Option<String>,
    #[serde(default = "items_default")]
    max_items: usize,
}
fn items_default() -> usize {
    10
}
#[derive(Deserialize, Serialize)]
struct ReadCursor {
    session_id: String,
    before_turn: Option<String>,
    epoch: String,
    revision: i64,
    end: usize,
}
fn decode<T: serde::de::DeserializeOwned>(args: Value) -> Result<T> {
    serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))
}
fn short(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}
pub(crate) fn is_control_tool(tool: &str) -> bool {
    matches!(
        tool,
        "session_create"
            | "session_clone"
            | "session_prompt"
            | "session_cancel"
            | "session_park"
            | "session_resume"
            | "session_close"
            | "operation_get"
            | "session_wait"
            | "session_read"
    )
}

pub(crate) fn tools(identity: &ExternalIdentity) -> Vec<Value> {
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    let mut rows = Vec::new();
    if identity.client.control_sessions {
        for (name, description, properties, required, read_only) in [
            (
                "session_create",
                "Create a standalone ACP session on a granted host/root. Omitted model, mode and axes take the hat's saved defaults for that agent; explicitly named values win. Poll operation_get for the launch outcome. Compare result.launch_mode.requested and actual before sending work that requires a particular mode. Only status confirmed proves the requested mode was applied; report mismatches, missing read-back and refusal codes without silently retrying in another mode. Counts toward this client's live session capacity (parked sessions included) and a fixed creation rate limit; see hennery_capabilities.limits.",
                json!({"request_key":id,"host_id":id,"agent":id,"cwd":{"type":"string","maxLength":4096},"config":{"type":"object","properties":{"model":{"type":"string"},"mode":{"type":"string"},"axes":{"type":"object"},"cache_retention":{"enum":["inherit","5m","1h"]}},"additionalProperties":false}}),
                vec!["request_key", "host_id", "agent", "cwd"],
                false,
            ),
            (
                "session_clone",
                "Create a fresh standalone session from a scoped source session's reported configuration. Copies settings only; no transcript, native session identity or family relationship. Counts toward this client's live session capacity (parked sessions included) and a fixed creation rate limit; see hennery_capabilities.limits.",
                json!({"request_key":id,"source_session_id":id}),
                vec!["request_key", "source_session_id"],
                false,
            ),
            (
                "session_prompt",
                "Send text or sealed image uploads. Default auto can steer the current attached turn. Queue waits for a new turn. Parked sessions resume with current grant and source-policy checks. Poll operation_get for the actual turn_id and result.delivery (steering or turn). Confirmed steering admission stays running until the target turn ends.",
                json!({"request_key":id,"session_id":id,"delivery":{"type":"string","enum":["auto","queue"],"default":"auto"},"text":{"type":"string","maxLength":32768},"attachments":{"type":"array","items":id,"maxItems":20}}),
                vec!["request_key", "session_id"],
                false,
            ),
            (
                "session_cancel",
                "Cancel only the explicitly named turn. Never cancels a newer turn; an already-ended intended turn returns its outcome.",
                json!({"request_key":id,"session_id":id,"turn_id":id}),
                vec!["request_key", "session_id", "turn_id"],
                false,
            ),
            (
                "session_park",
                "Park the session through its host; the durable operation reports confirmation or uncertain delivery.",
                json!({"request_key":id,"session_id":id}),
                vec!["request_key", "session_id"],
                false,
            ),
            (
                "session_resume",
                "Explicitly resume a stored session with current host path, hat and MCP-source policy checks.",
                json!({"request_key":id,"session_id":id}),
                vec!["request_key", "session_id"],
                false,
            ),
            (
                "session_close",
                "Explicitly close a session without deleting its transcript or other sessions.",
                json!({"request_key":id,"session_id":id}),
                vec!["request_key", "session_id"],
                false,
            ),
            (
                "operation_get",
                "Recover this client's operation by operation_id or request_key (exactly one). Returns current delivery/turn status without executing again.",
                json!({"operation_id":id,"request_key":id}),
                vec![],
                true,
            ),
            (
                "session_wait",
                "Wait at most ten seconds for a specific operation to complete, fail or need operator input. Disconnecting a wait never cancels accepted work.",
                json!({"operation_id":id,"timeout_ms":{"type":"integer","minimum":0,"maximum":10000}}),
                vec!["operation_id"],
                true,
            ),
        ] {
            rows.push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},"annotations":{"readOnlyHint":read_only,"destructiveHint":!read_only,"idempotentHint":true,"openWorldHint":!read_only}}));
        }
    }
    if identity.client.read_transcript {
        rows.push(json!({"name":"session_read","description":"Read bounded canonical transcript excerpts, newest items first by page. Stable item IDs/versions and opaque continuation. For complete large items, pass item_id and offset; append item_json chunks until next_offset is null, keeping version fixed. content_truncated marks excerpts only. Does not acknowledge operator attention.","inputSchema":{"type":"object","properties":{"session_id":id,"before_turn":id,"item_id":{"type":"string","maxLength":1024},"offset":{"type":"integer","minimum":0},"version":{"type":"integer","minimum":0},"cursor":{"type":"string","maxLength":2048},"max_items":{"type":"integer","minimum":1,"maximum":10}},"required":["session_id"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}}));
    }
    for row in &mut rows {
        row["outputSchema"] =
            json!({"type":"object","properties":{"data":{}},"required":["data"],"additionalProperties":false});
    }
    rows
}

pub(crate) async fn invoke(state: &AppState, identity: &ExternalIdentity, tool: &str, args: Value) -> Result<Value> {
    state.store.external_roots(identity)?;
    if tool == "session_read" {
        ensure!(identity.client.read_transcript, "external_transcript_forbidden");
    } else {
        ensure!(identity.client.control_sessions, "external_control_forbidden");
    }
    after_startup(state);
    let data = match tool {
        "operation_get" => {
            let q: Operation = decode(args)?;
            ensure!(
                q.operation_id.as_deref().is_none_or(short) && q.request_key.as_deref().is_none_or(short),
                "invalid_arguments"
            );
            serde_json::to_value(state.store.external_operation(
                identity,
                q.operation_id.as_deref(),
                q.request_key.as_deref(),
            )?)?
        }
        "session_wait" => {
            let q: Wait = decode(args)?;
            ensure!(short(&q.operation_id) && q.timeout_ms <= 10_000, "invalid_arguments");
            let deadline = tokio::time::Instant::now() + Duration::from_millis(q.timeout_ms);
            let mut changes = state.hub.subscribe();
            loop {
                let (receipt, waiting) = state.store.external_wait_snapshot(identity, &q.operation_id)?;
                if waiting
                    || matches!(
                        receipt.state.as_str(),
                        "completed" | "failed" | "cancelled" | "not_delivered" | "delivery_unknown"
                    )
                    || tokio::time::Instant::now() >= deadline
                {
                    break json!({"operation":receipt,"waiting_on_operator":waiting});
                }
                tokio::select! {_=tokio::time::sleep_until(deadline)=>{},_=tokio::time::sleep(Duration::from_millis(250))=>{},_=changes.recv()=>{}}
            }
        }
        "session_read" => {
            let permit = state
                .external_commands
                .reads
                .clone()
                .try_acquire_owned()
                .map_err(|_| anyhow::anyhow!("operation_limit"))?;
            let (state_, identity, q) = (state.clone(), identity.clone(), decode(args)?);
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                read(&state_, &identity, q)
            })
            .await??
        }
        _ => {
            let key = match tool {
                "session_create" => {
                    let q: Create = decode(args.clone())?;
                    ensure!(
                        short(&q.host_id) && short(&q.agent) && q.cwd.len() <= 4096,
                        "invalid_arguments"
                    );
                    q.request_key
                }
                "session_clone" => {
                    let q: CloneSession = decode(args.clone())?;
                    ensure!(short(&q.source_session_id), "invalid_arguments");
                    q.request_key
                }
                "session_prompt" => {
                    let q: Prompt = decode(args.clone())?;
                    ensure!(
                        short(&q.session_id)
                            && (!q.text.trim().is_empty() || !q.attachments.is_empty())
                            && q.text.len() <= 32 * 1024
                            && q.attachments.len() <= 20
                            && q.attachments.iter().all(|v| short(v)),
                        "invalid_arguments"
                    );
                    q.request_key
                }
                "session_cancel" => {
                    let q: Cancel = decode(args.clone())?;
                    ensure!(short(&q.session_id) && short(&q.turn_id), "invalid_arguments");
                    q.request_key
                }
                "session_park" | "session_resume" | "session_close" => {
                    let q: Lifecycle = decode(args.clone())?;
                    ensure!(short(&q.session_id), "invalid_arguments");
                    q.request_key
                }
                _ => anyhow::bail!("unknown_tool"),
            };
            serde_json::to_value(state.store.external_admit(identity, tool, &key, &args)?)?
        }
    };
    ensure!(serde_json::to_vec(&data)?.len() <= 256 * 1024, "result_too_large");
    // A long wait/read cannot publish data using an expired/revoked token.
    state.store.external_roots(identity)?;
    Ok(json!({"data":data}))
}

fn cut_value(value: &mut Value, budget: &mut usize, truncated: &mut bool) {
    match value {
        Value::String(text) => {
            let mut end = (*budget).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if end < text.len() {
                text.truncate(end);
                *truncated = true;
            }
            *budget = budget.saturating_sub(end);
        }
        Value::Array(values) => {
            if values.len() > 64 {
                values.truncate(64);
                *truncated = true;
            }
            for value in values {
                cut_value(value, budget, truncated);
            }
        }
        Value::Object(values) => {
            let keys: Vec<_> = values.keys().cloned().collect();
            for (i, key) in keys.iter().enumerate() {
                if i >= 64 {
                    values.remove(key);
                    *truncated = true;
                } else if !matches!(
                    key.as_str(),
                    "id" | "turn_id" | "ts" | "kind" | "client_id" | "operation_id" | "sha256"
                ) {
                    cut_value(&mut values[key], budget, truncated);
                }
            }
        }
        _ => {}
    }
}
fn read(state: &AppState, identity: &ExternalIdentity, q: Read) -> Result<Value> {
    read_canonical(state, q, |session| {
        state
            .store
            .external_authorized_read(identity, session, true)
            .map(|_| ())
    })
}

/// Bounded canonical view transport; the caller supplies its own authorization,
/// rechecked before reading and immediately before returning any content.
pub(crate) fn read_canonical(state: &AppState, q: Read, authorize: impl Fn(&str) -> Result<()>) -> Result<Value> {
    ensure!(
        short(&q.session_id) && q.before_turn.as_deref().is_none_or(short) && (1..=10).contains(&q.max_items),
        "invalid_arguments"
    );
    ensure!(q.cursor.is_none() || q.before_turn.is_none(), "invalid_arguments");
    ensure!(
        q.item_id.as_ref().is_none_or(|s| !s.is_empty() && s.len() <= 1024),
        "invalid_arguments"
    );
    ensure!(q.offset.is_none() || q.item_id.is_some(), "invalid_arguments");
    authorize(&q.session_id)?;
    let cursor: Option<ReadCursor> = q
        .cursor
        .as_deref()
        .map(|raw| -> Result<_> {
            ensure!(raw.len() <= 2048, "invalid_arguments");
            serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(raw)
                    .map_err(|_| anyhow::anyhow!("invalid_arguments"))?,
            )
            .map_err(|_| anyhow::anyhow!("invalid_arguments"))
        })
        .transpose()?;
    if let Some(c) = &cursor {
        ensure!(
            c.session_id == q.session_id && c.before_turn.as_deref().is_none_or(short),
            "invalid_arguments"
        );
    }
    let before = cursor
        .as_ref()
        .and_then(|c| c.before_turn.as_deref())
        .or(q.before_turn.as_deref());
    let raw = crate::view::read_page(&state.store, &q.session_id, before, 1, 256 * 1024)?
        .ok_or_else(|| anyhow::anyhow!("invalid_arguments"))?;
    let page: hennery_view::api::ItemPage = serde_json::from_str(&raw)?;
    if let Some(item_id) = q.item_id.as_deref() {
        ensure!(q.cursor.is_none(), "invalid_arguments");
        let item = page
            .items
            .iter()
            .find(|i| i.id == item_id)
            .ok_or_else(|| anyhow::anyhow!("not_found"))?;
        let raw = serde_json::to_string(item)?;
        let offset = q.offset.unwrap_or(0);
        ensure!(
            offset <= raw.len() && raw.is_char_boundary(offset) && (offset == 0 || q.version.is_some()),
            "invalid_arguments"
        );
        ensure!(
            q.version.is_none_or(|version| version == item.version),
            "resync_required"
        );
        let mut end = (offset + 12 * 1024).min(raw.len());
        while !raw.is_char_boundary(end) {
            end -= 1;
        }
        authorize(&q.session_id)?;
        return Ok(
            json!({"item_id":item.id,"version":item.version,"turn_id":item.turn_id,"epoch":page.epoch,"revision":page.revision,"item_json":&raw[offset..end],"offset":offset,"next_offset":if end<raw.len(){Some(end)}else{None}}),
        );
    }
    let end = if let Some(c) = &cursor {
        ensure!(c.epoch == page.epoch && c.revision == page.revision, "resync_required");
        ensure!(c.end <= page.items.len(), "invalid_arguments");
        c.end
    } else {
        page.items.len()
    };
    let start = end.saturating_sub(q.max_items);
    let mut items = Vec::new();
    let mut truncated = false;
    for item in &page.items[start..end] {
        let mut value = serde_json::to_value(item)?;
        cut_value(&mut value, &mut (12 * 1024), &mut truncated);
        items.push(value);
    }
    let next = if start > 0 {
        Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&ReadCursor {
            session_id: q.session_id.clone(),
            before_turn: before.map(str::to_owned),
            epoch: page.epoch.clone(),
            revision: page.revision,
            end: start,
        })?))
    } else {
        None
    };
    authorize(&q.session_id)?;
    Ok(
        json!({"items":items,"revision":page.revision,"epoch":page.epoch,"next_cursor":next,"older":page.older||start>0,"before_turn":page.items.first().and_then(|i|i.turn_id.as_deref()),"content_truncated":truncated}),
    )
}

pub fn after_startup(state: &AppState) {
    if state.external_commands.started.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(error) = state.store.external_recover_operations() {
        state.external_commands.started.store(false, Ordering::Release);
        tracing::error!(code=%error_code(&error),"external operation recovery failed");
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {biased;()=state.shutdown.cancelled()=>break,_=tick.tick()=>{}}
            if let Err(error) = crate::external_tools::dispatch_answers(&state) {
                tracing::warn!(code=%error_code(&error),"external answer dispatch deferred");
            }
            if let Err(error) = crate::external_attachments::cleanup(&state) {
                tracing::warn!(code=%error_code(&error),"external upload cleanup deferred");
            }
            if let Err(error) = state.store.external_settle_operations() {
                tracing::warn!(code=%error_code(&error),"external operation settlement deferred");
            }
            let pending = match state.store.external_pending() {
                Ok(p) => p,
                Err(_) => continue,
            };
            for (mut command, args) in pending {
                let runtime = state.external_commands.clone();
                let Ok(permit) = runtime.permits.clone().try_acquire_owned() else {
                    break;
                };
                if !runtime
                    .flights
                    .lock()
                    .expect("external operations")
                    .insert(command.operation_id.clone())
                {
                    continue;
                }
                let state = state.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let _flight = Flight {
                        runtime,
                        id: command.operation_id.clone(),
                    };
                    tokio::select! {biased;()=state.shutdown.cancelled()=>{},result=execute(&state,&mut command,args)=>{
                        if let Err(error)=result {let _=state.store.external_finish(&command,"failed",Some(&error_code(&error)),None);}
                    }}
                });
            }
        }
    });
}
async fn resolved(state: &AppState, host: &str, path: &str) -> Result<()> {
    let p = crate::resolve::resolve_on_host(state, host, path)
        .await
        .map_err(|_| anyhow::anyhow!("resolve_unavailable"))?;
    ensure!(p.is_dir && p.exists && p.canonical == path, "cwd_moved");
    Ok(())
}
async fn preflight(state: &AppState, command: &mut Command, args: &Value) -> Result<()> {
    let client = state.store.external_execution_client(command)?;
    let (host, cwd, hat) = if matches!(command.tool.as_str(), "session_create" | "session_clone") {
        (
            args["host_id"].as_str().unwrap_or_default().to_owned(),
            args["cwd"].as_str().unwrap_or_default().to_owned(),
            state
                .store
                .external_target_hat_in(&state.store.conn(), command)?
                .ok_or_else(|| anyhow::anyhow!("not_found"))?,
        )
    } else {
        let s = state
            .store
            .find_session(&command.session_id)?
            .ok_or_else(|| anyhow::anyhow!("not_found"))?;
        (s.host_id, s.cwd, s.hat_id)
    };
    {
        let conn = state.store.conn();
        state.store.external_guard_in(
            &conn,
            command,
            if matches!(command.tool.as_str(), "session_create" | "session_clone") {
                Some((&host, &cwd, &hat))
            } else {
                None
            },
        )?;
    }
    if matches!(
        command.tool.as_str(),
        "session_create" | "session_clone" | "session_prompt" | "session_resume"
    ) {
        let root = crate::external_control_store::root_for(&client, &host, &cwd)
            .ok_or_else(|| anyhow::anyhow!("not_found"))?;
        resolved(state, &host, &cwd).await?;
        if root != cwd {
            resolved(state, &host, root).await?;
        }
        if command.tool == "session_prompt" {
            command.resolved_prompt = Some(ResolvedPrompt {
                host,
                cwd,
                hat,
                root: root.into(),
            });
        }
    }
    Ok(())
}
pub(crate) async fn response_value(response: Response) -> Result<(bool, Value)> {
    let success = response.status().is_success();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"code":"operation_failed"}));
    Ok((success, value))
}
async fn execute(state: &AppState, command: &mut Command, args: Value) -> Result<()> {
    if command.tool == "session_prompt" {
        let s = state
            .store
            .find_session(&command.session_id)?
            .ok_or_else(|| anyhow::anyhow!("not_found"))?;
        if s.open_turn_id.is_some() {
            if state.store.external_steering_candidate(command, &state.hub)? {
                if let Err(error) = preflight(state, command, &args).await {
                    if error.to_string() == "resolve_unavailable" {
                        state.store.defer_external_steering_in(&state.store.conn(), command)?;
                        return Ok(());
                    }
                    return Err(error);
                }
                state.store.dispatch_external_steering(command, &state.hub)?;
            }
            return Ok(());
        }
        if s.lifecycle == "starting"
            || s.activity.as_deref() == Some("blocked")
            || !state.store.open_pending(&s.id)?.is_empty()
        {
            return Ok(());
        }
        if s.lifecycle == "active" && state.store.prompt_must_queue(&s.id)? {
            return Ok(());
        }
    }
    preflight(state, command, &args).await?;
    if command.tool == "session_prompt"
        && state
            .store
            .find_session(&command.session_id)?
            .is_some_and(|s| s.lifecycle == "parked")
    {
        let (success, value) = response_value(
            crate::api::resume_authorized(state.clone(), command.session_id.clone(), Some(command.clone())).await,
        )
        .await?;
        if !success {
            if value["code"] == "delivery_unknown" {
                return Ok(());
            }
            anyhow::bail!("resume_failed");
        }
    }
    if !state.store.external_begin(command)? {
        return Ok(());
    }
    let args = state.store.external_arguments(command)?;
    if crate::external_attachments::handles(&command.tool) {
        let value = crate::external_attachments::execute(state, command, args).await?;
        return state.store.external_finish(command, "completed", None, Some(&value));
    }
    if crate::external_tools::handles(&command.tool) {
        match crate::external_tools::execute(state, command, args).await {
            Ok(Some(result)) => return state.store.external_finish(command, "completed", None, Some(&result)),
            Ok(None) => return Ok(()),
            Err(error) if error.to_string() == "delivery_unknown" => {
                return state
                    .store
                    .external_finish(command, "uncertain", Some("delivery_unknown"), None);
            }
            Err(error) => return Err(error),
        }
    }
    let external = Some(command.clone());
    let state_ = state.clone();
    let id = command.session_id.clone();
    let response = match command.tool.as_str() {
        "session_create" | "session_clone" => {
            let protocol_explicit = args.get("config").and_then(|v| v.get("protocol")).is_some();
            let q: Create = decode(args)?;
            crate::api::start_in_hat(
                state_,
                StartSessionRequest {
                    protocol_explicit,
                    host_id: q.host_id,
                    cwd: q.cwd,
                    agent: q.agent,
                    config: q.config,
                },
                None,
                external,
            )
            .await
        }
        "session_prompt" => {
            let q: Prompt = decode(args)?;
            let content = {
                let conn = state.store.conn();
                state.store.external_guard_in(&conn, command, None)?;
                q.content(&conn, &state.store, command)?
            };
            crate::api::prompt_authorized(
                state_,
                id,
                PromptRequest {
                    content,
                    request_key: Some(format!("external:{}", command.operation_id)),
                },
                external,
            )
            .await
        }
        "session_resume" => crate::api::resume_authorized(state_, id, external).await,
        "session_park" => crate::api::park_authorized(state_, id, external).await,
        "session_close" => crate::api::close_authorized(state_, id, external).await,
        "session_cancel" => crate::api::cancel_authorized(state_, id, external).await,
        _ => anyhow::bail!("unknown_tool"),
    };
    let (success, value) = response_value(response).await?;
    if value["external_queued"] == true {
        return state.store.external_finish(command, "queued", None, None);
    }
    let code = value["code"]
        .as_str()
        .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
    let status = if success {
        if command.tool == "session_prompt" {
            "running"
        } else {
            "completed"
        }
    } else if code == Some("delivery_unknown") {
        "uncertain"
    } else {
        "failed"
    };
    state.store.external_finish(command, status, code, Some(&value))
}
fn error_code(error: &anyhow::Error) -> String {
    let s = error.to_string();
    if s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        s
    } else {
        "operation_failed".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        external_clients::{NewClient, RootGrant},
        store::Store,
    };
    use hennery_kernel::{
        hosts::{Enrollment, Hosts},
        operator::Operator,
    };
    fn world() -> (tempfile::TempDir, AppState, ExternalIdentity) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let hosts = Hosts::open(&db).unwrap();
        hosts
            .register(
                "host",
                &Enrollment {
                    public_key: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".into(),
                    name: "test".into(),
                    platform: "test".into(),
                    host_version: "test".into(),
                },
                0,
            )
            .unwrap();
        let hat = hosts.host("host").unwrap().unwrap().default_hat_id;
        let state = AppState::new(Store::open(&db).unwrap(), hosts, Operator::open(&db).unwrap());
        state
            .store
            .create_session("session", "host", "fake", "/project", &hat, None)
            .unwrap();
        state
            .store
            .ingest("session", 1, &SessionBody::session_started("start", "agent"))
            .unwrap();
        let (_, token) = state
            .store
            .issue_external_client(&NewClient {
                scope: None,
                label: "test".into(),
                hat_id: hat,
                roots: vec![RootGrant {
                    host_id: "host".into(),
                    root: "/project".into(),
                }],
                read_metadata: true,
                read_transcript: true,
                control_sessions: true,
                existing_sessions: true,
                session_capacity: None,
                expires_in_days: 1,
                inbox_worker: false,
            })
            .unwrap();
        let identity = state.store.authenticate_external(&token).unwrap().unwrap();
        (dir, state, identity)
    }
    fn world_with_capacity(capacity: u32) -> (tempfile::TempDir, AppState, ExternalIdentity) {
        let (dir, state, _) = world();
        let hat = state.hosts.host("host").unwrap().unwrap().default_hat_id;
        let (_, token) = state
            .store
            .issue_external_client(&NewClient {
                scope: None,
                label: "capped".into(),
                hat_id: hat,
                roots: vec![RootGrant {
                    host_id: "host".into(),
                    root: "/project".into(),
                }],
                read_metadata: true,
                read_transcript: true,
                control_sessions: true,
                existing_sessions: true,
                session_capacity: Some(capacity),
                expires_in_days: 1,
                inbox_worker: false,
            })
            .unwrap();
        let identity = state.store.authenticate_external(&token).unwrap().unwrap();
        (dir, state, identity)
    }
    fn create_args(key: &str) -> Value {
        json!({"request_key":key,"host_id":"host","cwd":"/project","agent":"fake"})
    }
    /// Admits a create, dispatches it far enough to own a live session row
    /// bound to the client, and completes the operation.
    fn bind(state: &AppState, identity: &ExternalIdentity, key: &str) -> String {
        let receipt = state
            .store
            .external_admit(identity, "session_create", key, &create_args(key))
            .unwrap();
        let (command, _) = state
            .store
            .external_pending()
            .unwrap()
            .into_iter()
            .find(|(c, _)| c.operation_id == receipt.operation_id)
            .unwrap();
        state.store.external_begin(&command).unwrap();
        let hat = state.hosts.host("host").unwrap().unwrap().default_hat_id;
        state
            .store
            .create_session_authorized(
                &receipt.session_id,
                "host",
                "fake",
                "/project",
                &hat,
                None,
                crate::store::McpContext::NONE,
                Some(&command),
            )
            .unwrap();
        state.store.external_finish(&command, "completed", None, None).unwrap();
        receipt.session_id
    }
    #[test]
    fn multi_hat_create_freezes_actual_hat_at_admission_and_fences_rule_changes() {
        use crate::external_clients::GrantScope;
        use hennery_kernel::hats::{HatChange, NewRule};
        let (_dir, state, legacy) = world();
        let HatChange::Done(other) = state.hosts.create_hat("Second", None, 0).unwrap() else {
            panic!()
        };
        let old = legacy.client.scope.hat_ids[0].clone();
        let (_, token) = state
            .store
            .issue_external_client(&NewClient {
                scope: Some(GrantScope {
                    hat_ids: vec![old.clone(), other.id.clone()],
                    all_hats: false,
                    roots: vec![RootGrant {
                        host_id: "host".into(),
                        root: "/".into(),
                    }],
                    all_hosts: false,
                }),
                hat_id: String::new(),
                roots: vec![],
                label: "Multi".into(),
                read_metadata: true,
                read_transcript: true,
                control_sessions: true,
                existing_sessions: true,
                session_capacity: None,
                expires_in_days: 1,
                inbox_worker: false,
            })
            .unwrap();
        state
            .hosts
            .replace_path_rules(
                "host",
                &[NewRule {
                    prefix: "/second".into(),
                    hat_id: other.id.clone(),
                    verified: true,
                }],
            )
            .unwrap();
        let identity = state.store.authenticate_external(&token).unwrap().unwrap();
        state
            .store
            .external_admit(
                &identity,
                "session_create",
                "multi-create",
                &json!({"request_key":"multi-create","host_id":"host","cwd":"/second","agent":"fake"}),
            )
            .unwrap();
        let (command, _) = state.store.external_pending().unwrap().remove(0);
        let conn = state.store.conn();
        assert_eq!(
            state.store.external_target_hat_in(&conn, &command).unwrap(),
            Some(other.id.clone())
        );
        state
            .store
            .external_guard_in(&conn, &command, Some(("host", "/second", &other.id)))
            .unwrap();
        drop(conn);
        state.hosts.replace_path_rules("host", &[]).unwrap();
        let conn = state.store.conn();
        // Both hats are granted; a new current hat is still not the admitted
        // target. Neither the old nor new placement may dispatch this request.
        assert!(
            state
                .store
                .external_guard_in(&conn, &command, Some(("host", "/second", &other.id)))
                .is_err()
        );
        assert!(
            state
                .store
                .external_guard_in(&conn, &command, Some(("host", "/second", &old)))
                .is_err()
        );
    }

    #[test]
    fn partial_hat_purge_scrubs_uncreated_operations_and_preserves_other_hats_work() {
        use crate::external_clients::GrantScope;
        use hennery_kernel::hats::{HatChange, NewRule, PurgeStart};
        let (_dir, state, legacy) = world();
        let original = legacy.client.scope.hat_ids[0].clone();
        let HatChange::Done(other) = state.hosts.create_hat("Purge target", None, 0).unwrap() else {
            panic!()
        };
        state
            .hosts
            .replace_path_rules(
                "host",
                &[NewRule {
                    prefix: "/private-project".into(),
                    hat_id: other.id.clone(),
                    verified: true,
                }],
            )
            .unwrap();
        let (_, token) = state
            .store
            .issue_external_client(&NewClient {
                label: "Multi purge fixture".into(),
                hat_id: String::new(),
                roots: vec![],
                scope: Some(GrantScope {
                    hat_ids: vec![original.clone(), other.id.clone()],
                    all_hats: false,
                    roots: vec![],
                    all_hosts: true,
                }),
                read_metadata: true,
                read_transcript: true,
                control_sessions: true,
                existing_sessions: true,
                session_capacity: None,
                expires_in_days: 1,
                inbox_worker: false,
            })
            .unwrap();
        let identity = state.store.authenticate_external(&token).unwrap().unwrap();
        let doomed=state.store.external_admit(&identity,"session_create","doomed",&json!({"request_key":"doomed","host_id":"host","cwd":"/private-project/sensitive-name","agent":"fake","config":{"model":"sensitive-model"}})).unwrap();
        let retained = state
            .store
            .external_admit(
                &identity,
                "session_create",
                "retained",
                &json!({"request_key":"retained","host_id":"host","cwd":"/project","agent":"fake"}),
            )
            .unwrap();
        let moved = state
            .store
            .external_admit(
                &identity,
                "session_create",
                "moved",
                &json!({"request_key":"moved","host_id":"host","cwd":"/private-project/moved","agent":"fake"}),
            )
            .unwrap();
        let (command, _) = state
            .store
            .external_pending()
            .unwrap()
            .into_iter()
            .find(|(c, _)| c.operation_id == moved.operation_id)
            .unwrap();
        state.store.external_begin(&command).unwrap();
        state
            .store
            .create_session(
                &moved.session_id,
                "host",
                "fake",
                "/private-project/moved",
                &other.id,
                None,
            )
            .unwrap();
        state
            .store
            .external_finish(&command, "completed", None, Some(&json!({"retained":true})))
            .unwrap();
        state.store.close_now(&moved.session_id).unwrap();
        assert!(matches!(
            state.store.reassign_hat(&moved.session_id, &original).unwrap(),
            crate::store::Reassign::Done(_)
        ));
        assert!(matches!(
            state.hosts.begin_purge(&other.id, 0).unwrap(),
            PurgeStart::Frozen { .. }
        ));
        let conn = state.store.conn();
        let row:(String,Option<String>,String,Option<String>,String)=conn.query_row("SELECT state,code,args,target_hat_id,session_id FROM external_operations WHERE owner_id = ?1 AND id=?2",rusqlite::params![state.store.owner_id(),doomed.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
        assert_eq!(
            row,
            ("failed".into(), Some("gone".into()), "{}".into(), None, String::new())
        );
        let remaining: (String, String, Option<String>) = conn
            .query_row(
                "SELECT state,args,target_hat_id FROM external_operations WHERE owner_id = ?1 AND id=?2",
                rusqlite::params![state.store.owner_id(), retained.operation_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(remaining.0, "queued");
        assert!(remaining.1.contains("/project"));
        assert_eq!(remaining.2, Some(original.clone()));
        let moved_result: (String, String) = conn
            .query_row(
                "SELECT state,result FROM external_operations WHERE owner_id = ?1 AND id=?2",
                rusqlite::params![state.store.owner_id(), moved.operation_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(moved_result, ("completed".into(), json!({"retained":true}).to_string()));

        drop(conn);
        assert!(state.hosts.finish_purge(&other.id).unwrap());
        let current = state.store.authenticate_external(&token).unwrap().unwrap();
        assert_eq!(current.client.scope.hat_ids, [original]);
        assert!(state.store.external_roots(&legacy).is_ok());
    }

    #[tokio::test]
    async fn completed_steering_leaves_queue_before_reconciliation_and_pagination() {
        use hennery_proto::frames::{
            AgentIsolation, Capabilities, Capability, CollectorFrame, SteeringOutcome, TurnOutcome,
        };
        for end_first in [false, true] {
            let (_dir, state, identity) = world();
            let (mailbox, mut frames) = tokio::sync::mpsc::unbounded_channel();
            let socket = state
                .hub
                .register(
                    "host",
                    mailbox,
                    Capabilities(vec![Capability::Steering]),
                    AgentIsolation::default(),
                )
                .unwrap();
            state.hub.mark_ready("host", socket.conn_id);
            state
                .store
                .conn()
                .execute(
                    "UPDATE sessions SET steering_supported=1 WHERE owner_id=?1 AND id='session'",
                    [state.store.owner_id()],
                )
                .unwrap();
            state
                .store
                .open_turn("session", "target", &[json!({"type":"text","text":"first"})])
                .unwrap();
            state
                .store
                .ingest(
                    "session",
                    2,
                    &SessionBody::TurnStarted {
                        turn_id: "target".into(),
                        request_id: "start".into(),
                    },
                )
                .unwrap();
            let args = json!({"request_key":"hint","session_id":"session","text":"hint"});
            let hint = state
                .store
                .external_admit(&identity, "session_prompt", "hint", &args)
                .unwrap();
            let (command, _) = state.store.external_pending().unwrap().remove(0);
            state.store.dispatch_external_steering(&command, &state.hub).unwrap();
            let CollectorFrame::Steer { request_id, .. } = frames.try_recv().unwrap() else {
                panic!("expected steering")
            };
            let tail = state
                .store
                .external_admit(&identity, "session_prompt", "tail", &args)
                .unwrap();
            let mut facts = [
                SessionBody::SteeringResult {
                    request_id,
                    outcome: SteeringOutcome::Injected,
                },
                SessionBody::TurnEnded {
                    turn_id: "target".into(),
                    outcome: TurnOutcome::Completed,
                    error: None,
                    usage: None,
                    stop_reason: None,
                },
            ];
            if end_first {
                facts.reverse();
            }
            state.store.ingest("session", 3, &facts[0]).unwrap();
            let list = || {
                crate::external_tools::invoke(
                    &state,
                    &identity,
                    "session_queue",
                    json!({"session_id":"session","limit":1}),
                )
            };
            assert_eq!(
                list().await.unwrap()["data"]["operations"][0]["operation_id"],
                hint.operation_id
            );
            state.store.ingest("session", 4, &facts[1]).unwrap();
            let receipt = state
                .store
                .external_operation(&identity, Some(&hint.operation_id), None)
                .unwrap();
            assert_eq!(receipt.state, "completed");
            let page = list().await.unwrap();
            assert_eq!(
                page["data"]["operations"][0]["operation_id"], tail.operation_id,
                "{page}"
            );
        }
    }

    #[tokio::test]
    async fn external_steering_rechecks_authority_and_target_after_realpath_preflight() {
        use hennery_proto::frames::{AgentIsolation, Capabilities, Capability};
        for change in [
            "grant",
            "cwd",
            "policy",
            "new_turn",
            "host_capability",
            "unsent_mailbox",
            "settlement_failure",
            "deadline",
        ] {
            let (_dir, state, identity) = world();
            let (mailbox, mut frames) = tokio::sync::mpsc::unbounded_channel();
            let caps = if change == "host_capability" {
                vec![]
            } else {
                vec![Capability::Steering]
            };
            let socket = state
                .hub
                .register("host", mailbox, Capabilities(caps), AgentIsolation::default())
                .unwrap();
            state.hub.mark_ready("host", socket.conn_id);
            let conn = state.store.conn();
            conn.execute("UPDATE sessions SET open_turn_id='target',activity='running',steering_supported=1 WHERE owner_id=?1 AND id='session'",[state.store.owner_id()]).unwrap();
            drop(conn);
            let args = json!({"request_key":"test","session_id":"session","text":"live"});
            state
                .store
                .external_admit(&identity, "session_prompt", "test", &args)
                .unwrap();
            let (mut command, _) = state.store.external_pending().unwrap().remove(0);
            command.resolved_prompt = Some(ResolvedPrompt {
                host: "host".into(),
                cwd: "/project".into(),
                root: "/project".into(),
                hat: state.hosts.host("host").unwrap().unwrap().default_hat_id,
            });
            if change == "grant" {
                state.store.revoke_external_client(&command.client_id).unwrap();
            }
            let conn = state.store.conn();
            match change {
                "cwd" => {
                    conn.execute(
                        "UPDATE sessions SET cwd='/project/moved' WHERE owner_id=?1 AND id='session'",
                        [state.store.owner_id()],
                    )
                    .unwrap();
                }
                "policy" => {
                    conn.execute("UPDATE hats SET mcp_source_policy='managed_only',mcp_policy_revision=mcp_policy_revision+1 WHERE owner_id=?1",[state.store.owner_id()]).unwrap();
                }
                "new_turn" => {
                    conn.execute(
                        "UPDATE sessions SET open_turn_id='successor' WHERE owner_id=?1 AND id='session'",
                        [state.store.owner_id()],
                    )
                    .unwrap();
                }
                "unsent_mailbox" => frames.close(),
                "settlement_failure" => {
                    frames.close();
                    conn.execute_batch("CREATE TEMP TRIGGER force_settlement_failure BEFORE UPDATE OF state ON external_operations WHEN OLD.state='running' AND NEW.state='queued' BEGIN SELECT RAISE(ABORT,'unsent settlement failed'); END;").unwrap();
                }
                _ => {}
            }
            drop(conn);
            let result = state.store.dispatch_external_steering(&command, &state.hub);
            if matches!(change, "policy" | "cwd") {
                assert!(result.is_err(), "{change}");
            } else {
                result.unwrap();
            }
            if change == "settlement_failure" {
                state.store.expire_steering(i64::MAX).unwrap();
                assert_eq!(
                    state
                        .store
                        .external_operation(&identity, Some(&command.operation_id), None)
                        .unwrap()
                        .state,
                    "delivery_unknown"
                );
            }
            if change == "deadline" {
                assert!(matches!(
                    frames.try_recv(),
                    Ok(hennery_proto::frames::CollectorFrame::Steer { .. })
                ));
                state.store.expire_steering(i64::MAX).unwrap();
                let receipt = state
                    .store
                    .external_operation(&identity, Some(&command.operation_id), None)
                    .unwrap();
                assert_eq!(receipt.state, "delivery_unknown");
                assert_eq!(receipt.turn_id.as_deref(), Some("target"));
                assert!(state.store.external_pending().unwrap().is_empty());
            } else {
                assert!(frames.try_recv().is_err(), "{change}");
            }
            if matches!(change, "new_turn" | "host_capability" | "unsent_mailbox") {
                let receipt = state
                    .store
                    .external_operation(&identity, Some(&command.operation_id), None)
                    .unwrap();
                assert_eq!(receipt.state, "queued");
                assert_eq!(receipt.turn_id, None);
                assert!(state.store.external_pending().unwrap().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn revocation_at_final_handoff_does_not_send_or_leave_an_unsent_turn_open() {
        let (_dir, state, identity) = world();
        state
            .store
            .external_admit(
                &identity,
                "session_prompt",
                "prompt",
                &json!({"request_key":"prompt","session_id":"session","text":"test"}),
            )
            .unwrap();
        let (mut command, _) = state.store.external_pending().unwrap().remove(0);
        command.turn_id = Some("turn".into());
        state.store.external_begin(&command).unwrap();
        let prompt = crate::content::check(vec![json!({"type":"text","text":"test"})]).unwrap();
        state
            .store
            .open_prompt_authorized(
                "session",
                command.turn_id.as_deref().unwrap(),
                &prompt,
                &mut None,
                None,
                Some(&command),
            )
            .unwrap();
        state.store.revoke_external_client(&command.client_id).unwrap();
        let polled = AtomicBool::new(false);
        let future = std::future::poll_fn(|_| {
            polled.store(true, Ordering::SeqCst);
            Poll::Ready(Err(RequestError::NotConnected))
        });
        assert!(
            guarded_request(&state, Some(&command), "prompt", "request", future)
                .await
                .is_err()
        );
        assert!(!polled.load(Ordering::SeqCst));
        assert!(
            state
                .store
                .find_session("session")
                .unwrap()
                .unwrap()
                .open_turn_id
                .is_none()
        );
    }

    #[test]
    fn origin_reflects_the_client_s_current_inbox_worker_marker_not_a_stale_snapshot() {
        let (_dir, state, identity) = world();
        let command = admitted(&state, &identity, "session_resume");
        let conn = state.store.conn();
        let origin = command.origin(&conn, state.store.owner_id());
        assert_eq!(
            origin,
            InputOrigin::ExternalClient {
                client_id: identity.client.client_id.clone(),
                operation_id: command.operation_id.clone(),
                inbox_worker: false,
            }
        );
        conn.execute(
            "UPDATE external_clients SET inbox_worker=1 WHERE owner_id = ?1 AND id=?2",
            rusqlite::params![state.store.owner_id(), identity.client.client_id],
        )
        .unwrap();
        let InputOrigin::ExternalClient { inbox_worker, .. } = command.origin(&conn, state.store.owner_id()) else {
            panic!("expected an external client origin")
        };
        assert!(inbox_worker);
    }

    fn admitted(state: &AppState, identity: &ExternalIdentity, tool: &str) -> Command {
        state
            .store
            .external_admit(
                identity,
                tool,
                tool,
                &json!({"request_key":tool,"session_id":"session"}),
            )
            .unwrap();
        let (command, _) = state
            .store
            .external_pending()
            .unwrap()
            .into_iter()
            .find(|(c, _)| c.tool == tool)
            .unwrap();
        state.store.external_begin(&command).unwrap();
        command
    }

    #[tokio::test]
    async fn unsent_attach_cleanup_is_fenced_against_a_newer_operator_attach() {
        for newer in [false, true] {
            let (_dir, state, identity) = world();
            let command = admitted(&state, &identity, "session_resume");
            {
                let conn = state.store.conn();
                conn.execute(
                    "UPDATE sessions SET lifecycle='starting' WHERE owner_id=?1 AND id='session'",
                    [state.store.owner_id()],
                )
                .unwrap();
                state.store.external_attach_in(&conn, &command).unwrap();
                if newer {
                    conn.execute(
                        "UPDATE sessions SET lifecycle='starting' WHERE owner_id=?1 AND id='session'",
                        [state.store.owner_id()],
                    )
                    .unwrap();
                }
            }
            state.store.revoke_external_client(&command.client_id).unwrap();
            let future = async { panic!("revoked attach must not be sent") };
            assert!(
                guarded_request(&state, Some(&command), "resume", "request", future)
                    .await
                    .is_err()
            );
            assert_eq!(
                state.store.find_session("session").unwrap().unwrap().lifecycle,
                if newer { "starting" } else { "failed" }
            );
        }
    }

    #[tokio::test]
    async fn unsent_close_clears_only_its_own_durable_intent() {
        for newer in [false, true] {
            let (_dir, state, identity) = world();
            let command = admitted(&state, &identity, "session_close");
            state.store.record_close_authorized("session", Some(&command)).unwrap();
            if newer {
                state.store.record_close_request("session").unwrap();
            }
            state.store.revoke_external_client(&command.client_id).unwrap();
            let future = async { panic!("revoked close must not be sent") };
            assert!(
                guarded_request(&state, Some(&command), "close", "request", future)
                    .await
                    .is_err()
            );
            let requested: bool = state
                .store
                .conn()
                .query_row(
                    "SELECT close_requested FROM sessions WHERE owner_id=?1 AND id='session'",
                    [state.store.owner_id()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(requested, newer);
        }
    }

    #[test]
    fn final_handoff_refuses_a_park_overtaken_by_operator_resume() {
        let (_dir, state, identity) = world();
        let command = admitted(&state, &identity, "session_park");
        state.store.record_park_authorized("session", Some(&command)).unwrap();
        let conn = state.store.conn();
        assert!(state.store.external_handoff_in(&conn, &command, "park").is_ok());
        conn.execute(
            "INSERT INTO events(owner_id,session_id,kind,body,ts) VALUES(?1,'session','operator_resumed','{}','now')",
            [state.store.owner_id()],
        )
        .unwrap();
        assert!(state.store.external_handoff_in(&conn, &command, "park").is_err());
    }

    #[test]
    fn scope_change_before_mutation_refuses_prompt_without_opening_a_turn() {
        let (_dir, state, identity) = world();
        let command = admitted(&state, &identity, "session_prompt");
        state
            .store
            .conn()
            .execute(
                "UPDATE sessions SET cwd='/outside' WHERE owner_id=?1 AND id='session'",
                [state.store.owner_id()],
            )
            .unwrap();
        let prompt = crate::content::check(vec![json!({"type":"text","text":"test"})]).unwrap();
        assert!(
            state
                .store
                .open_prompt_authorized("session", "turn", &prompt, &mut None, None, Some(&command))
                .is_err()
        );
        assert!(
            state
                .store
                .find_session("session")
                .unwrap()
                .unwrap()
                .open_turn_id
                .is_none()
        );
    }

    #[test]
    fn restart_clears_a_close_intent_that_never_reached_the_host_handoff() {
        let (_dir, state, identity) = world();
        let command = admitted(&state, &identity, "session_close");
        state.store.record_close_authorized("session", Some(&command)).unwrap();
        state.store.external_recover_operations().unwrap();
        let receipt = state
            .store
            .external_operation(&identity, Some(&command.operation_id), None)
            .unwrap();
        assert_eq!(receipt.state, "failed");
        assert_eq!(receipt.code.as_deref(), Some("not_delivered"));
        let requested: bool = state
            .store
            .conn()
            .query_row(
                "SELECT close_requested FROM sessions WHERE owner_id=?1 AND id='session'",
                [state.store.owner_id()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!requested);
    }

    #[test]
    fn idle_worker_needs_no_database_write_lock() {
        let (_dir, state, identity) = world();
        let command = admitted(&state, &identity, "session_close");
        state.store.external_finish(&command, "completed", None, None).unwrap();
        state.store.conn().execute_batch("PRAGMA query_only=ON").unwrap();
        state.store.external_recover_operations().unwrap();
        state.store.external_settle_operations().unwrap();
    }
    async fn ordinary_answer(state: &AppState, identity: &ExternalIdentity) -> Command {
        use hennery_proto::frames::{Indexed, PendingExtract, PendingKind};
        state.store.ingest("session",2,&SessionBody::PendingOpened{pending_id:"form".into(),indexed:Indexed{pending:Some(Box::new(PendingExtract{id:"form".into(),kind:PendingKind::Elicitation,option_ids:None,title:None})),..Default::default()},payload:json!({"message":"Name","requestedSchema":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}})}).unwrap();
        let args = json!({"request_key":"answer","session_id":"session","pending_id":"form","action":"accept","content":{"name":"test"}});
        state
            .store
            .external_admit(identity, "session_answer", "answer", &args)
            .unwrap();
        let (command, _) = state.store.external_pending().unwrap().remove(0);
        assert!(state.store.external_begin(&command).unwrap());
        crate::external_tools::execute(state, &command, args).await.unwrap();
        command
    }
    #[tokio::test]
    async fn external_answer_recovery_retries_only_through_its_guarded_outbox_once_per_connection() {
        let (_dir, state, identity) = world();
        let command = ordinary_answer(&state, &identity).await;
        state.store.external_recover_operations().unwrap();
        assert_eq!(
            state
                .store
                .external_operation(&identity, Some(&command.operation_id), None)
                .unwrap()
                .state,
            "delivery_unknown"
        );
        assert!(state.store.answers_to_send("host").unwrap().is_empty());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let registration = state
            .hub
            .register("host", tx, Default::default(), Default::default())
            .unwrap();
        state.hub.mark_ready("host", registration.conn_id);
        crate::external_tools::dispatch_answers(&state).unwrap();
        let first = serde_json::to_value(rx.try_recv().unwrap()).unwrap();
        assert_eq!(first["pending_id"], "form");
        crate::external_tools::dispatch_answers(&state).unwrap();
        assert!(rx.try_recv().is_err());
        state.hub.unregister("host", registration.conn_id);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let registration = state
            .hub
            .register("host", tx, Default::default(), Default::default())
            .unwrap();
        state.hub.mark_ready("host", registration.conn_id);
        crate::external_tools::dispatch_answers(&state).unwrap();
        let second = serde_json::to_value(rx.try_recv().unwrap()).unwrap();
        assert_eq!(first, second);
        state.store.revoke_external_client(&identity.client.client_id).unwrap();
        crate::external_tools::dispatch_answers(&state).unwrap();
        assert!(rx.try_recv().is_err());
        assert!(state.store.open_pending("session").unwrap()[0].answered);
    }
    #[tokio::test]
    async fn revocation_of_an_unsent_ordinary_answer_reopens_the_form_for_the_operator() {
        let (_dir, state, identity) = world();
        let command = ordinary_answer(&state, &identity).await;
        assert!(state.store.open_pending("session").unwrap()[0].answered);
        state.store.revoke_external_client(&identity.client.client_id).unwrap();
        crate::external_tools::dispatch_answers(&state).unwrap();
        assert!(!state.store.open_pending("session").unwrap()[0].answered);
        let conn = state.store.conn();
        let (status, args): (String, String) = conn
            .query_row(
                "SELECT state,args FROM external_operations WHERE owner_id=?1 AND id=?2",
                rusqlite::params![state.store.owner_id(), command.operation_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, "cancelled");
        assert_eq!(args, "{}");
    }
    #[tokio::test]
    async fn revoked_catalog_authority_never_polls_the_probe_future() {
        let (_dir, state, identity) = world();
        state.store.revoke_external_client(&identity.client.client_id).unwrap();
        let result = crate::external_tools::guarded_catalog(
            &state,
            Some(&identity),
            "host",
            "/project",
            &identity.client.scope.hat_ids[0],
            async { panic!("revoked probe must never be polled") },
        )
        .await;
        assert!(result.is_err());
    }
    #[tokio::test]
    async fn image_staging_expiry_keeps_accepted_prompts_and_deletion_scrubs_clone_sources() {
        let (_dir, state, identity) = world();
        let args = json!({"request_key":"upload","session_id":"session","mime_type":"image/png","size":8,"sha256":"a".repeat(64)});
        let receipt = state
            .store
            .external_admit(&identity, "attachment_upload_begin", "upload", &args)
            .unwrap();
        let (command, _) = state.store.external_pending().unwrap().remove(0);
        state.store.external_begin(&command).unwrap();
        crate::external_attachments::execute(&state, &command, args)
            .await
            .unwrap();
        {
            let conn = state.store.conn();
            conn.execute(
                "UPDATE external_uploads SET sealed=1,received=size,expires_at=0 WHERE owner_id=?1 AND id=?2",
                rusqlite::params![state.store.owner_id(), receipt.operation_id],
            )
            .unwrap();
        }
        // Admission requires unexpired staging. Bind before moving the clock.
        {
            let conn = state.store.conn();
            conn.execute(
                "UPDATE external_uploads SET expires_at=?3 WHERE owner_id=?1 AND id=?2",
                rusqlite::params![
                    state.store.owner_id(),
                    receipt.operation_id,
                    hennery_kernel::secret::unix_now() + 60
                ],
            )
            .unwrap();
        }
        let prompt = state
            .store
            .external_admit(
                &identity,
                "session_prompt",
                "image-prompt",
                &json!({"request_key":"image-prompt","session_id":"session","attachments":[receipt.operation_id]}),
            )
            .unwrap();
        {
            let conn = state.store.conn();
            conn.execute(
                "UPDATE external_uploads SET expires_at=0 WHERE owner_id=?1 AND id=?2",
                rusqlite::params![state.store.owner_id(), receipt.operation_id],
            )
            .unwrap();
            conn.execute(
                "UPDATE sessions SET model='test' WHERE owner_id=?1 AND id='session'",
                [state.store.owner_id()],
            )
            .unwrap();
        }
        crate::external_attachments::cleanup(&state).unwrap();
        let count: i64 = state
            .store
            .conn()
            .query_row(
                "SELECT count(*) FROM external_uploads WHERE owner_id=?1",
                [state.store.owner_id()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        let clone = state
            .store
            .external_admit(
                &identity,
                "session_clone",
                "clone",
                &json!({"request_key":"clone","source_session_id":"session"}),
            )
            .unwrap();
        state
            .store
            .ingest(
                "session",
                2,
                &SessionBody::SessionParked {
                    reason: hennery_proto::frames::ParkReason::Idle,
                },
            )
            .unwrap();
        state.store.close_now("session").unwrap();
        assert!(matches!(
            state.store.delete_session("session", None).unwrap(),
            crate::store::Deletion::Done { .. }
        ));
        let conn = state.store.conn();
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM external_uploads WHERE owner_id=?1",
                [state.store.owner_id()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM external_operation_uploads WHERE owner_id=?1",
                [state.store.owner_id()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        let (status, args, source): (String, String, Option<String>) = conn
            .query_row(
                "SELECT state,args,source_session_id FROM external_operations WHERE owner_id=?1 AND id=?2",
                rusqlite::params![state.store.owner_id(), clone.operation_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(status, "failed");
        assert_eq!(args, "{}");
        assert!(source.is_none());
        let session: String = conn
            .query_row(
                "SELECT session_id FROM external_operations WHERE owner_id=?1 AND id=?2",
                rusqlite::params![state.store.owner_id(), prompt.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(session.is_empty());
    }
    #[tokio::test]
    async fn queued_auto_resume_recovery_preserves_handed_prompts_and_retires_unsent_attaches() {
        for handed in [false, true] {
            let (_dir, state, identity) = world();
            let args = json!({"request_key":"resume-prompt","session_id":"session","text":"keep this after reconnect"});
            let op = state
                .store
                .external_admit(&identity, "session_prompt", "resume-prompt", &args)
                .unwrap();
            let (command, _) = state.store.external_pending().unwrap().remove(0);
            {
                let conn = state.store.conn();
                conn.execute(
                    "UPDATE sessions SET lifecycle='starting' WHERE owner_id=?1 AND id='session'",
                    [state.store.owner_id()],
                )
                .unwrap();
                state.store.external_attach_in(&conn, &command).unwrap();
                if handed {
                    state
                        .store
                        .external_request_in(&conn, &command, "resume-request")
                        .unwrap();
                }
            }
            state.store.external_recover_operations().unwrap();
            let receipt = state
                .store
                .external_operation(&identity, Some(&op.operation_id), None)
                .unwrap();
            if handed {
                assert_eq!(receipt.state, "queued");
                // The resume already crossed the final handoff. Neither queue
                // editing nor withdrawal may claim to undo that phase.
                for tool in ["operation_cancel", "session_queue_update"] {
                    let mut change = json!({"request_key":tool,"session_id":"session","operation_id":op.operation_id});
                    if tool == "session_queue_update" {
                        change["text"] = json!("replacement");
                    }
                    let change_op = state.store.external_admit(&identity, tool, tool, &change).unwrap();
                    let (change_command, _) = state
                        .store
                        .external_pending()
                        .unwrap()
                        .into_iter()
                        .find(|(c, _)| c.operation_id == change_op.operation_id)
                        .unwrap();
                    state.store.external_begin(&change_command).unwrap();
                    assert_eq!(
                        crate::external_tools::execute(&state, &change_command, change)
                            .await
                            .unwrap_err()
                            .to_string(),
                        "not_queued"
                    );
                }
                state
                    .store
                    .ingest("session", 2, &SessionBody::session_started("resume-request", "agent"))
                    .unwrap();
                let (_, recovered) = state
                    .store
                    .external_pending()
                    .unwrap()
                    .into_iter()
                    .find(|(c, _)| c.operation_id == op.operation_id)
                    .unwrap();
                assert_eq!(recovered, args);
            } else {
                assert_eq!(receipt.state, "failed");
                assert_eq!(receipt.code.as_deref(), Some("not_delivered"));
                assert_eq!(
                    state.store.find_session("session").unwrap().unwrap().lifecycle,
                    "failed"
                );
            }
        }
    }

    #[test]
    fn capacity_refuses_at_limit_and_reports_numbers() {
        let (_d, state, identity) = world_with_capacity(2);
        bind(&state, &identity, "a");
        let parked = bind(&state, &identity, "b");
        state
            .store
            .conn()
            .execute("UPDATE sessions SET lifecycle='parked' WHERE id=?1", [&parked])
            .unwrap();
        let err = state
            .store
            .external_admit(&identity, "session_create", "c", &create_args("c"))
            .unwrap_err();
        assert_eq!(err.to_string(), "session_limit");
        let r = err
            .downcast_ref::<crate::external_control_store::LimitRefusal>()
            .unwrap();
        assert_eq!(r.data, json!({"code":"session_limit","live":2,"limit":2}));
        assert_eq!(
            r.text,
            "session_limit: 2 of 2 live sessions in use; close sessions created by this client to free capacity"
        );
        let err = state
            .store
            .external_admit(
                &identity,
                "session_clone",
                "d",
                &json!({"request_key":"d","source_session_id":parked}),
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "session_limit");
    }
    #[test]
    fn closed_session_frees_capacity() {
        let (_d, state, identity) = world_with_capacity(1);
        let s = bind(&state, &identity, "a");
        state.store.close_now(&s).unwrap();
        state
            .store
            .external_admit(&identity, "session_create", "b", &create_args("b"))
            .unwrap();
    }
    #[test]
    fn close_requested_session_frees_capacity() {
        let (_d, state, identity) = world_with_capacity(1);
        let s = bind(&state, &identity, "a");
        state
            .store
            .conn()
            .execute(
                "UPDATE sessions SET lifecycle='active', close_requested=1 WHERE id=?1",
                [&s],
            )
            .unwrap();
        state
            .store
            .external_admit(&identity, "session_create", "b", &create_args("b"))
            .unwrap();
    }
    #[test]
    fn guard_in_uses_client_capacity() {
        // The identity snapshot carries capacity 2 at admission; the dispatch
        // guard re-reads the stored client, which by then says 1.
        let (_d, state, identity) = world_with_capacity(2);
        bind(&state, &identity, "a");
        let r = state
            .store
            .external_admit(&identity, "session_create", "b", &create_args("b"))
            .unwrap();
        let (command, _) = state
            .store
            .external_pending()
            .unwrap()
            .into_iter()
            .find(|(c, _)| c.operation_id == r.operation_id)
            .unwrap();
        state
            .store
            .conn()
            .execute("UPDATE external_clients SET session_capacity=1", [])
            .unwrap();
        let hat = state.hosts.host("host").unwrap().unwrap().default_hat_id;
        let err = state
            .store
            .external_guard_in(&state.store.conn(), &command, Some(("host", "/project", &hat)))
            .unwrap_err();
        assert_eq!(err.to_string(), "session_limit");
    }

    #[test]
    fn rate_fuse_refuses_seventeenth_creation_in_window_even_with_large_capacity() {
        let (_d, state, identity) = world_with_capacity(1024);
        for n in 0..16 {
            state
                .store
                .external_admit(
                    &identity,
                    "session_create",
                    &format!("k{n}"),
                    &create_args(&format!("k{n}")),
                )
                .unwrap();
        }
        let err = state
            .store
            .external_admit(&identity, "session_create", "k16", &create_args("k16"))
            .unwrap_err();
        assert_eq!(err.to_string(), "session_rate_limit");
        let r = err
            .downcast_ref::<crate::external_control_store::LimitRefusal>()
            .unwrap();
        assert_eq!(r.data["used"], 16);
        assert_eq!(r.data["limit"], 16);
        assert_eq!(r.data["window_secs"], 60);
        let retry = r.data["retry_after"].as_i64().unwrap();
        assert!((1..=60).contains(&retry), "{retry}");
        assert!(
            r.text
                .starts_with("session_rate_limit: 16 sessions created in the last 60 s; retry after ")
        );
        state
            .store
            .conn()
            .execute("UPDATE external_operations SET created_at = created_at - 61", [])
            .unwrap();
        state
            .store
            .external_admit(&identity, "session_create", "k16", &create_args("k16"))
            .unwrap();
    }
    #[test]
    fn same_key_retry_does_not_consume_rate_budget() {
        let (_d, state, identity) = world_with_capacity(1024);
        for n in 0..16 {
            state
                .store
                .external_admit(
                    &identity,
                    "session_create",
                    &format!("k{n}"),
                    &create_args(&format!("k{n}")),
                )
                .unwrap();
        }
        let again = state
            .store
            .external_admit(&identity, "session_create", "k0", &create_args("k0"))
            .unwrap();
        assert_eq!(
            again.request_key_hash,
            state
                .store
                .external_admit(&identity, "session_create", "k0", &create_args("k0"))
                .unwrap()
                .request_key_hash
        );
        let total: i64 = state
            .store
            .conn()
            .query_row(
                "SELECT count(*) FROM external_operations WHERE tool='session_create'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total, 16);
    }
    #[test]
    fn clone_counts_toward_rate() {
        let (_d, state, identity) = world_with_capacity(1024);
        let source = bind(&state, &identity, "src");
        for n in 0..15 {
            state
                .store
                .external_admit(
                    &identity,
                    "session_create",
                    &format!("k{n}"),
                    &create_args(&format!("k{n}")),
                )
                .unwrap();
        }
        // 16 creations so far (1 bound + 15); the clone is the 17th.
        let err = state
            .store
            .external_admit(
                &identity,
                "session_clone",
                "cl",
                &json!({"request_key":"cl","source_session_id":source}),
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "session_rate_limit");
    }
    #[test]
    fn prompts_do_not_count_toward_rate() {
        let (_d, state, identity) = world_with_capacity(1024);
        for n in 0..16 {
            state
                .store
                .external_admit(
                    &identity,
                    "session_prompt",
                    &format!("p{n}"),
                    &json!({"request_key":format!("p{n}"),"session_id":"session","text":"hi"}),
                )
                .unwrap();
        }
        state
            .store
            .external_admit(&identity, "session_create", "k", &create_args("k"))
            .unwrap();
    }
    #[test]
    fn guard_in_does_not_apply_rate() {
        let (_d, state, identity) = world_with_capacity(1024);
        let r = state
            .store
            .external_admit(&identity, "session_create", "k", &create_args("k"))
            .unwrap();
        let (command, _) = state
            .store
            .external_pending()
            .unwrap()
            .into_iter()
            .find(|(c, _)| c.operation_id == r.operation_id)
            .unwrap();
        state
            .store
            .conn()
            .execute("UPDATE external_operations SET created_at = created_at - 61", [])
            .unwrap();
        for n in 0..16 {
            state
                .store
                .external_admit(
                    &identity,
                    "session_create",
                    &format!("k{n}"),
                    &create_args(&format!("k{n}")),
                )
                .unwrap();
        }
        let hat = state.hosts.host("host").unwrap().unwrap().default_hat_id;
        state
            .store
            .external_guard_in(&state.store.conn(), &command, Some(("host", "/project", &hat)))
            .unwrap();
    }
}
