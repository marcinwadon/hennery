//! The view API (client view spec §4; plan 4a-ii): a session's items, a
//! page of whole turns at a time and as a stream of changes, and the
//! session list's summaries, as a page and a stream. The items are
//! `hennery_view`'s fold of the stored events: nothing new is stored.
//!
//! Every read goes through the store, which names the owner in every
//! statement; a session route answers 404 for a session that is not the
//! owner's before it reads any event (A1). The streams take the hub as a
//! doorbell only: each reads the store from its own cursor, so a receiver
//! that lags loses nothing, it reads now (the review's A-2).
//!
//! What one connection holds at most (the security review's B-1, B-7):
//! - an item stream: a window of the fold of the session's current group
//!   (`Window::DEFAULT`: `WINDOW_MAX_ITEMS` items, `WINDOW_MAX_BYTES`; an
//!   item the window let go is read back from the transcript index when
//!   an event changes it, so a group of any length streams whole), the
//!   items it changed since the last send, up to `GROUP_MAX_QUESTIONS`
//!   questions of earlier groups the index does not have, and the queue
//!   (`QUEUE_BYTES`, or one message past it), plus the message being
//!   written. A resume adds what it sends, as JSON text, up to
//!   `RESUME_MAX_BYTES` (past it, `resync_required`), plus one window. A
//!   `catalog_changed` holds the session's catalogue as
//!   `GET /api/sessions/{id}/catalog` serves it, read as it is sent.
//! - the list stream: the summaries it last sent, one bounded list item
//!   per session of the owner's, and the queue.
//!
//! The list stream reads `LIST_COALESCE` after a ring, the rings meanwhile
//! absorbed (the plan review's 3): each fact moves a session's
//! `last_event_at`, so without the hold every chunk of a reply would be
//! an upsert for every subscriber. At most 4 upserts a second per active
//! session per subscriber, from ordinary events. A `session_deleted`
//! ring, or a lagged one, is read at once, with no hold: a purge of n
//! sessions can make n rounds at once per subscriber. A round that finds
//! no new event reads one statement; one that finds some also recounts
//! the sessions waiting (the owner's sessions, tombstones included).
//! - a page: `PAGE_MAX_BYTES` of items as JSON text, plus one group, plus
//!   the group being folded; then the page's text, built as they are
//!   dropped.

use crate::AppState;
use crate::api::{ListFilter, ListParams, changes_catalogue, error, internal, refuse_empty_hat};
use crate::store::{Store, stamp_ago};
use anyhow::Result;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::StreamExt;
use hennery_kernel::operator::Authenticated;
use hennery_proto::rest::EventDto;
use hennery_view::api::{
    SessionRemoved, SessionSummary, SummaryPage, TurnContent, WaitingChanged, anchor, parse_anchor,
};
use hennery_view::cap::{GROUP_MAX_QUESTIONS, ID_MAX_BYTES};
use hennery_view::{Body, Fold, Hydrate, Item, Window, group_key, question_id};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::Instant;
use tokio_stream::wrappers::ReceiverStream;

/// A page's groups when none is asked for, and the most one serves (A2).
pub const PAGE_DEFAULT_GROUPS: u32 = 20;
pub const PAGE_MAX_GROUPS: u32 = 100;
/// How long an entry page waits for the session's index to catch up
/// before it answers that the index is being built (503
/// `index_building`), the indexing going on behind it: a first opening of
/// a long session not yet indexed is not held for the whole of it.
pub const ENTRY_PAGE_INDEX_TIME: Duration = Duration::from_secs(1);
/// The most entries one page serves (`?entries=`): a client loading a
/// long window reads it in pages of this.
pub const PAGE_MAX_ENTRIES: u32 = 1000;
/// Events read and folded at a time: raw events are never all held.
const BATCH: u32 = 500;
/// Past either, a resume sends `resync_required` and the client fetches a
/// page instead (A5; the review's A-10). They bound what a resume sends,
/// not the work of reading it.
pub const RESUME_MAX_EVENTS: u32 = 20_000;
pub const RESUME_MAX_GROUPS: u32 = 20;
/// How long message and thought chunks are held, merged, before their
/// item is sent: a long reply would otherwise resend its whole text per
/// chunk (A5).
pub const COALESCE: Duration = Duration::from_millis(100);
/// How long the list stream holds after a ring before it reads (the plan
/// review's 3): one upsert per session per hold.
pub const LIST_COALESCE: Duration = Duration::from_millis(250);
/// How far back the list stream resumes (ACP core §9).
pub const LIST_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
/// The bytes of SSE messages one stream may have waiting for a slow
/// client (the security review's B-7). A message heavier than this alone
/// waits for an empty queue, then goes: an item is bounded by its caps,
/// and none is ever split or dropped.
pub const QUEUE_BYTES: usize = 16 << 20;
/// And how many, so a stream of small messages is bounded too.
const QUEUE_DEPTH: usize = 1024;
/// The keep-alive comment's period (ACP core §9).
const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// The most a page's items weigh, as JSON text (4a-i's whole-branch
/// review): past it the page drops its oldest groups, keeping the newest
/// one whatever it weighs, and says `older`. A group's fold is bounded
/// (`GROUP_MAX_BYTES` and its questions), so a page holds this, one group
/// more, and the group being folded.
pub const PAGE_MAX_BYTES: usize = 32 << 20;
/// The most a resume sends, as JSON text (the security review's B-1):
/// past it, `resync_required`, and the client fetches a page instead.
pub const RESUME_MAX_BYTES: usize = PAGE_MAX_BYTES;
/// The event that ends a session (plan 9a): nothing of it is written after,
/// and it makes no item; the item stream ends on it.
const SESSION_DELETED: &str = "session_deleted";

/// Every route here is an operator's (kernel spec §3.3).
pub fn router(state: AppState) -> Router {
    let routes = Router::new()
        .route("/api/view/sessions", get(summaries))
        .route("/api/view/sessions/{id}", get(page))
        .route("/api/view/sessions/{id}/work", get(work))
        .route("/api/view/sessions/{id}/family", get(family))
        .route("/api/view/sessions/{id}/takeover", axum::routing::post(takeover))
        .route("/api/view/sessions/{id}/read", axum::routing::post(mark_read))
        .route("/api/view/sessions/{id}/seen", axum::routing::post(mark_seen))
        .route("/api/view/sessions/{id}/questions/{pending_id}", get(question_card))
        .route("/api/view/sessions/{id}/turns/{turn_id}", get(undelivered_turn))
        .route("/api/stream/view/sessions/{id}", get(item_stream))
        .route("/api/stream/sessions", get(list_stream));
    hennery_kernel::auth::operator_only(routes, state.operator.clone()).with_state(state)
}

/// This collector process's epoch (`hennery_view::api::epoch`): its boot
/// token, 16 random hex digits, is made on first use. A restart, a
/// restored backup or a new fold each change it, and every client
/// resyncs once (the review's A-1).
pub fn epoch() -> &'static str {
    static EPOCH: OnceLock<String> = OnceLock::new();
    EPOCH.get_or_init(|| {
        let boot = hex::encode(hennery_kernel::secret::random_bytes::<8>());
        hennery_view::api::epoch(&boot)
    })
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found", "no such session")
}

async fn work(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if id.len() > 128 {
        return not_found();
    }
    match state.store.session_work(&id) {
        Ok(Some(work)) => Json(work).into_response(),
        Ok(None) => not_found(),
        Err(err) => internal(err),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadResult {
    event_id: i64,
}
async fn mark_seen(
    State(state): State<AppState>,
    Path(id): Path<String>,
    hennery_kernel::json::ApiJson(request): hennery_kernel::json::ApiJson<serde_json::Value>,
) -> Response {
    let Ok(request) = serde_json::from_value::<ReadResult>(request) else {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_arguments",
            "expected an activity event",
        );
    };
    if id.len() > 128 {
        return not_found();
    }
    if request.event_id <= 0 || request.event_id > 9_007_199_254_740_991 {
        return error(StatusCode::BAD_REQUEST, "invalid_arguments", "invalid activity event");
    }
    match state.store.mark_session_seen(&id, request.event_id, &state.hub) {
        Ok(Some(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Some(false)) => error(StatusCode::CONFLICT, "invalid_activity", "no such activity"),
        Ok(None) => not_found(),
        Err(err) => internal(err),
    }
}
async fn mark_read(
    State(state): State<AppState>,
    Path(id): Path<String>,
    hennery_kernel::json::ApiJson(request): hennery_kernel::json::ApiJson<serde_json::Value>,
) -> Response {
    let Ok(request) = serde_json::from_value::<ReadResult>(request) else {
        return error(StatusCode::BAD_REQUEST, "invalid_arguments", "expected a result event");
    };
    if id.len() > 128 {
        return not_found();
    }
    if request.event_id <= 0 || request.event_id > 9_007_199_254_740_991 {
        return error(StatusCode::BAD_REQUEST, "invalid_arguments", "invalid result event");
    }
    match state.store.mark_result_read(&id, request.event_id, &state.hub) {
        Ok(Some(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Some(false)) => error(StatusCode::CONFLICT, "invalid_result", "no such completed result"),
        Ok(None) => not_found(),
        Err(err) => internal(err),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FamilyParams {
    #[serde(default)]
    after: String,
    limit: Option<u32>,
}
async fn family(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<FamilyParams>) -> Response {
    if id.len() > 128 || q.after.len() > 128 {
        return error(StatusCode::BAD_REQUEST, "invalid_arguments", "invalid arguments");
    }
    match state
        .store
        .family_page(&id, &q.after, q.limit.unwrap_or(20).clamp(1, 100))
    {
        Ok(Some(page)) => Json(page).into_response(),
        Ok(None) => not_found(),
        Err(err) => internal(err),
    }
}
struct Takeover {}
impl<'de> Deserialize<'de> for Takeover {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
        if fields.is_empty() {
            Ok(Self {})
        } else {
            Err(serde::de::Error::custom("expected an empty object"))
        }
    }
}
async fn takeover(
    State(state): State<AppState>,
    Path(id): Path<String>,
    hennery_kernel::json::ApiJson(request): hennery_kernel::json::ApiJson<serde_json::Value>,
) -> Response {
    if serde_json::from_value::<Takeover>(request).is_err() {
        return error(StatusCode::BAD_REQUEST, "invalid_arguments", "expected an empty object");
    }
    if id.len() > 128 {
        return not_found();
    }
    match state.store.take_over_child(&id, &state.hub) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(err) => internal(err),
    }
}

async fn question_card(State(state): State<AppState>, Path((id, pending_id)): Path<(String, String)>) -> Response {
    match stored_question(&state.store, &id, &pending_id) {
        Ok(Some(item)) => Json(item).into_response(),
        Ok(None) => not_found(),
        Err(err) => internal(err),
    }
}

/// `GET /api/view/sessions` (A7): the session list's page, each item a
/// summary, filtered and paged as `GET /api/sessions` is.
async fn summaries(State(state): State<AppState>, Query(params): Query<ListParams>) -> Response {
    let filter = match ListFilter::parse(&params) {
        Ok(filter) => filter,
        Err(refused) => return refused.into_response(),
    };
    let page = || -> Result<SummaryPage> {
        // Before the list: the stream resumes after it, so a change made
        // meanwhile is sent again rather than missed.
        let revision = state.store.max_event_id()?;
        let page = state.store.list(&filter.query())?;
        Ok(SummaryPage {
            sidebar_pins: state
                .store
                .sidebar_pins()?
                .into_iter()
                .map(|s| state.store.family_summary(&s.session_id))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect(),
            sessions: page
                .sessions
                .into_iter()
                .map(|s| state.store.family_summary(&s.session_id))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect(),
            next_cursor: page.next_cursor,
            revision,
            epoch: epoch().to_string(),
            // The hat's alone of the filters: the counts are the list's
            // whole, not the page's.
            waiting: state.store.operator_waiting_count(filter.hat())?,
            counts: Some(state.store.list_counts(filter.hat())?),
            hats_waiting: state.store.hats_waiting()?,
        })
    };
    match page() {
        Ok(page) => Json(page).into_response(),
        Err(err) => internal(err),
    }
}

/// `GET /api/view/sessions/{id}`'s query: by turns (`before_turn`,
/// `limit`), or by entries when `entries` is given (`before`).
#[derive(Deserialize)]
struct PageParams {
    before_turn: Option<String>,
    limit: Option<String>,
    entries: Option<String>,
    before: Option<String>,
    from: Option<String>,
}

/// Where an entry page is read: the session's last entries, those before
/// a cursor, or those from an entry on (`?from=`, the session's start
/// with `from=1`).
#[derive(Debug, Clone, Copy)]
pub(crate) enum EntryAt<'a> {
    Last,
    Before(&'a str),
    From(i64),
}

/// `GET /api/view/sessions/{id}` (A2): whole groups of the session's items,
/// `limit` of them (20 by default, clamped to 1..=100), the last ones or
/// those before `before_turn`'s.
async fn page(State(state): State<AppState>, Path(id): Path<String>, Query(params): Query<PageParams>) -> Response {
    // Before anything else: a session that is not the owner's answers 404
    // having read no event (A1).
    match state.store.find_session_item(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(err) => return internal(err),
    }
    match state.store.session_scope_frozen(&id) {
        Ok(true) => return not_found(),
        Ok(false) => {}
        Err(err) => return internal(err),
    }
    if let Some(entries) = params.entries.as_deref() {
        let entries = match entries.parse::<u32>() {
            Ok(entries) => entries.clamp(1, PAGE_MAX_ENTRIES),
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid", "entries must be a whole number"),
        };
        let from = match params.from.as_deref() {
            None => None,
            Some(_) if params.before.is_some() => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "invalid",
                    "from and before cannot both be given",
                );
            }
            Some(from) => match from.parse::<i64>() {
                Ok(from) if from >= 1 => Some(from),
                _ => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "invalid",
                        "from must be an entry number, 1 or more",
                    );
                }
            },
        };
        // Catching up and reading are the store's work: off the async
        // threads.
        let (store, session, before) = (state.store.clone(), id.clone(), params.before.clone());
        let read = tokio::task::spawn_blocking(move || {
            let at = match (&before, from) {
                (Some(before), _) => EntryAt::Before(before.as_str()),
                (None, Some(from)) => EntryAt::From(from),
                (None, None) => EntryAt::Last,
            };
            read_entry_page(&store, &session, at, entries, PAGE_MAX_BYTES, ENTRY_PAGE_INDEX_TIME)
        })
        .await;
        let read = match read {
            Ok(read) => read,
            Err(err) => return internal(anyhow::anyhow!("the entry page's read ended: {err}")),
        };
        return match read {
            EntryRead::Page(page) => ([(header::CONTENT_TYPE, "application/json")], page).into_response(),
            EntryRead::Building { indexed_to, revision } => {
                keep_indexing(&state, &id);
                let mut response = error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "index_building",
                    format!(
                        "the transcript index of this session is being built ({indexed_to} of {revision} events): read the page by turns and try again later"
                    ),
                );
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
                response
            }
            EntryRead::BadCursor => error(
                StatusCode::BAD_REQUEST,
                "invalid",
                "before is not a cursor of this session",
            ),
            EntryRead::StaleCursor => error(
                StatusCode::BAD_REQUEST,
                "stale_cursor",
                "the transcript was renumbered since this cursor was made: read the last page again",
            ),
            EntryRead::Unavailable(err) => {
                tracing::error!(session = %id, "the transcript index is unavailable: {err:#}");
                error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "index_unavailable",
                    "the transcript index of this session is unavailable: read the page by turns",
                )
            }
        };
    }
    let limit = match params.limit.as_deref().map(str::parse::<u32>) {
        None => PAGE_DEFAULT_GROUPS,
        Some(Ok(limit)) => limit.clamp(1, PAGE_MAX_GROUPS),
        Some(Err(_)) => return error(StatusCode::BAD_REQUEST, "invalid", "limit must be a whole number"),
    };
    match read_page(&state.store, &id, params.before_turn.as_deref(), limit, PAGE_MAX_BYTES) {
        Ok(Some(page)) => ([(header::CONTENT_TYPE, "application/json")], page).into_response(),
        Ok(None) => error(
            StatusCode::BAD_REQUEST,
            "invalid",
            "before_turn is not a turn of this session",
        ),
        Err(err) => internal(err),
    }
}

/// A page of `limit` groups, ending before `before_turn`'s or at the
/// revision, as `ItemPage`'s JSON; `None` when `before_turn` names no turn
/// of the session. Past `budget` bytes of items, its oldest groups are left
/// out (`older`), the newest kept.
pub(crate) fn read_page(
    store: &Store,
    id: &str,
    before_turn: Option<&str>,
    limit: u32,
    budget: usize,
) -> Result<Option<String>> {
    read_page_between(store, id, before_turn, limit, budget, || {})
}

/// How often a page that a rebuild of the index overtook is read.
const PAGE_READS: usize = 3;

/// `read_page`, with `between` run after a page's history was read and
/// before its generation is looked at again.
///
/// The page is of the generation from before its history was read, and is
/// read again if the index was begun anew meanwhile (a root learnt late),
/// so its items and its epoch agree. One overtaken `PAGE_READS` times is
/// served as last read: its epoch is past already, so the stream that
/// connects with it resyncs.
fn read_page_between(
    store: &Store,
    id: &str,
    before_turn: Option<&str>,
    limit: u32,
    budget: usize,
    mut between: impl FnMut(),
) -> Result<Option<String>> {
    let mut read = 1;
    loop {
        let generation = store.index_generation(id)?;
        let page = read_page_of(store, id, before_turn, limit, budget, generation)?;
        between();
        if read == PAGE_READS || store.index_generation_stands(id, generation)? {
            return Ok(page);
        }
        read += 1;
    }
}

/// `read_page`'s one reading, under `generation`.
fn read_page_of(
    store: &Store,
    id: &str,
    before_turn: Option<&str>,
    limit: u32,
    budget: usize,
    generation: i64,
) -> Result<Option<String>> {
    // First: the page reads no event past it (A3).
    let revision = store.revision(id)?;
    let end = match before_turn {
        None => revision + 1,
        Some(turn) => match turn_start(store, id, turn)? {
            Some(start) => start,
            None => return Ok(None),
        },
    };
    let until = (end - 1).min(revision);
    let starts = store.group_starts(id, end, limit + 1)?;
    let limit = limit as usize;
    // The preamble counts as a group: with fewer starts than `limit`, the
    // page holds it too.
    let (start, mut older) = if starts.len() > limit {
        (starts[limit - 1], true)
    } else if starts.len() == limit {
        let start = starts[limit - 1];
        (start, store.has_events_before(id, start)?)
    } else {
        (0, false)
    };
    // Group by group: each group's items are taken when the next begins
    // (locality: nothing later changes them), overlaid and written out, and
    // the fold holds one group at a time (the review's A-6; 4a-i's
    // whole-branch review).
    let mut groups = PageGroups {
        groups: VecDeque::new(),
        cursors: VecDeque::new(),
        bytes: 0,
        budget,
        dropped: false,
    };
    let mut fold = Fold::new();
    let mut after = start - 1;
    loop {
        let batch = store.view_events_between(id, after, until, BATCH, revision)?;
        let Some(last) = batch.last() else { break };
        after = last.event_id;
        for event in &batch {
            if event.kind == SESSION_DELETED {
                continue;
            }
            if event.kind == "user_turn" {
                groups.push(written(store, id, fold.take())?, fold.turn().map(str::to_owned));
            }
            fold.apply(event, &unanswerable);
        }
    }
    groups.push(written(store, id, fold.take())?, fold.turn().map(str::to_owned));
    older |= groups.dropped;
    // Each item's text is dropped as the page's is written: the two are
    // never both held whole (the security review's 6c).
    let before_cursor = groups.cursors.front().cloned().flatten();
    let mut page = String::from("{\"items\":[");
    let mut first = true;
    while let Some(group) = groups.groups.pop_front() {
        for item in group {
            if !first {
                page.push(',');
            }
            first = false;
            page.push_str(&item);
        }
    }
    page.push_str(&format!(
        "],\"revision\":{revision},\"epoch\":{},\"older\":{older}",
        serde_json::to_string(&item_epoch(generation))?
    ));
    if let Some(cursor) = before_cursor {
        page.push_str(&format!(",\"before_turn\":{}", serde_json::to_string(&cursor)?));
    }
    page.push('}');
    Ok(Some(page))
}

/// What `read_entry_page` answers.
#[derive(Debug)]
pub(crate) enum EntryRead {
    /// The page, as `EntryPage`'s JSON.
    Page(String),
    /// `before` is not a cursor of this session.
    BadCursor,
    /// `before` is of another generation of the session's index.
    StaleCursor,
    /// The session's index cannot be caught up, nor rebuilt: the page by
    /// turns is the way to the session (503 `index_unavailable`).
    Unavailable(anyhow::Error),
    /// The index did not catch up within the page's time: how far it is
    /// (`indexed_to`) of the session's events (`revision`); the page by
    /// turns meanwhile (503 `index_building`).
    Building { indexed_to: i64, revision: i64 },
}

/// The sessions an entry page left the index of to be built behind it.
static INDEXING: OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = OnceLock::new();

/// Go on indexing the session behind a page that could not wait for it,
/// once at a time per session, so the next page finds it further on
/// without waiting for the scan.
fn keep_indexing(state: &AppState, id: &str) {
    let indexing = INDEXING.get_or_init(Default::default);
    if !indexing.lock().expect("indexing set").insert(id.to_string()) {
        return;
    }
    let (store, session) = (state.store.clone(), id.to_string());
    tokio::task::spawn_blocking(move || {
        if let Err(err) = store.catch_up(&session) {
            tracing::warn!(session = %session, "the transcript index failed: {err:#}");
        }
        indexing.lock().expect("indexing set").remove(&session);
    });
}

/// An entry page's cursor (`EntryPage::before`): bound to the session,
/// the fold and the index's generation, never to the collector's boot,
/// so a restart keeps it good.
#[derive(Serialize, Deserialize)]
struct EntryCursor {
    v: u8,
    s: String,
    f: i64,
    g: i64,
    /// The page holds the entries before this one.
    b: i64,
}

const ENTRY_CURSOR_VERSION: u8 = 1;
const ENTRY_CURSOR_MAX_BYTES: usize = 512;

fn encode_cursor(cursor: &EntryCursor) -> Result<String> {
    use base64::Engine;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(cursor)?))
}

fn decode_cursor(raw: &str) -> Option<EntryCursor> {
    use base64::Engine;
    if raw.len() > ENTRY_CURSOR_MAX_BYTES {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw).ok()?;
    let cursor: EntryCursor = serde_json::from_slice(&bytes).ok()?;
    (cursor.v == ENTRY_CURSOR_VERSION).then_some(cursor)
}

/// A page of `entries` entries at `at`: the session's last, those before
/// a cursor, or those from an entry on, as `EntryPage`'s JSON. The index
/// is caught up first, so the page holds every applied event (its
/// `revision`). Past `budget` bytes of items a page's far end is left
/// out (`older` for a page read back; a page read from an entry on keeps
/// its oldest and leaves its newest).
///
/// The session opens whatever the index's state: an index that cannot
/// be read back is reset and built again (once in
/// `history::REBUILD_AGAIN_AFTER`, `history::repairing`), and one that
/// cannot be caught up even so is `Unavailable`, which sends the client
/// to the page by turns; neither is an error of the request. One with
/// more to catch up than `time` allows is `Building`, the page by turns
/// meanwhile.
pub(crate) fn read_entry_page(
    store: &Store,
    id: &str,
    at: EntryAt<'_>,
    entries: u32,
    budget: usize,
    time: Duration,
) -> EntryRead {
    match crate::history::repairing(store, id, || read_entry_page_once(store, id, at, entries, budget, time)) {
        Ok(page) => {
            if matches!(page, EntryRead::Page(_)) {
                store.index_fine(id);
            }
            page
        }
        Err(err) => EntryRead::Unavailable(err),
    }
}

/// `read_entry_page`'s one attempt: catch the index up, within `time`,
/// then read.
fn read_entry_page_once(
    store: &Store,
    id: &str,
    at: EntryAt<'_>,
    entries: u32,
    budget: usize,
    time: Duration,
) -> Result<EntryRead> {
    let progress = store.catch_up_within(id, time)?;
    if !progress.done {
        return Ok(EntryRead::Building {
            indexed_to: progress.indexed_to,
            revision: store.revision(id)?,
        });
    }
    // One read transaction for the state, the entries, the turn and the
    // questions: a re-fold meanwhile (a new generation) cannot give a
    // page from two.
    let mut conn = store.conn();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    let page = read_entry_page_in(store, &tx, id, at, entries, budget)?;
    tx.commit()?;
    Ok(page)
}

/// `read_entry_page`'s read, on `conn`, in the caller's transaction.
pub(crate) fn read_entry_page_in(
    store: &Store,
    conn: &rusqlite::Connection,
    id: &str,
    at: EntryAt<'_>,
    entries: u32,
    budget: usize,
) -> Result<EntryRead> {
    let Some(state) = store.index_state_in(conn, id)? else {
        // A session that is not the owner's, or a tombstone: the route
        // answered 404 before this (A1), so only a delete racing it.
        return Ok(EntryRead::BadCursor);
    };
    let before_entry = match at {
        EntryAt::Last | EntryAt::From(_) => None,
        EntryAt::Before(raw) => {
            let Some(cursor) = decode_cursor(raw) else {
                return Ok(EntryRead::BadCursor);
            };
            if cursor.s != id || cursor.b < 1 || cursor.b > state.next_entry {
                return Ok(EntryRead::BadCursor);
            }
            if cursor.f != state.fold_version || cursor.g != state.generation {
                return Ok(EntryRead::StaleCursor);
            }
            Some(cursor.b)
        }
    };
    // Read within the budget (the far end left out, the near one kept
    // whatever it weighs) and each written out once: the page never
    // holds an item's text twice (the security review's 6c). A page read
    // back comes newest first and is turned round below.
    let (rows, older, backwards) = match at {
        EntryAt::From(from) => {
            let (rows, older) = store.entries_from_in(conn, id, from, entries, budget)?;
            (rows, older, false)
        }
        _ => {
            let (rows, older) = store.entries_before_in(conn, id, before_entry, entries, budget)?;
            (rows, older, true)
        }
    };
    let mut written: Vec<(i64, String, String)> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for row in rows {
        let mut item = row.item;
        item.entry = Some(row.entry);
        overlay_in(store, conn, id, &mut item)?;
        ids.push(item.id.clone());
        written.push((row.entry, row.group_id, serde_json::to_string(&item)?));
    }
    if backwards {
        written.reverse();
    }
    let first = written.first().map(|(entry, group, _)| (*entry, group.clone()));
    let turn = match &first {
        Some((entry, group)) => store.page_turn_in(conn, id, group, *entry)?,
        None => None,
    };
    // The cursor of the page before: at the first entry held, or, for a
    // page from past the end that holds nothing, at the end, so a page
    // that is `older` always has one.
    let before_at = match (&first, older, at) {
        (Some((entry, _)), true, _) => Some(*entry),
        (None, true, EntryAt::From(from)) => Some(from.min(state.next_entry)),
        _ => None,
    };
    let before = match before_at {
        Some(entry) => Some(encode_cursor(&EntryCursor {
            v: ENTRY_CURSOR_VERSION,
            s: id.to_string(),
            f: state.fold_version,
            g: state.generation,
            b: entry,
        })?),
        None => None,
    };
    // The open questions the page does not hold, each as the store has
    // it (never one left out, up to the cap: the security review's B-2).
    let mut pinned = Vec::new();
    for pending in store.open_pending_in(conn, id, u32::MAX)? {
        if !shown(&pending.pending_id) || ids.iter().any(|id| *id == question_id(&pending.pending_id)) {
            continue;
        }
        if pinned.len() == GROUP_MAX_QUESTIONS {
            break;
        }
        if let Some(mut item) = store.question_snapshot_in(conn, id, &pending.pending_id)? {
            item.entry = store.entry_of_in(conn, id, &item.id)?;
            pinned.push(item);
        }
    }
    let mut page = String::from("{\"items\":[");
    for (at, (_, _, text)) in written.iter().enumerate() {
        if at > 0 {
            page.push(',');
        }
        page.push_str(text);
    }
    page.push_str("],\"pinned\":");
    page.push_str(&serde_json::to_string(&pinned)?);
    if let Some(turn) = turn {
        page.push_str(",\"turn\":");
        page.push_str(&serde_json::to_string(&turn)?);
    }
    page.push_str(&format!(
        ",\"revision\":{},\"epoch\":{},\"older\":{older}",
        state.indexed_to,
        serde_json::to_string(&item_epoch(state.generation))?
    ));
    if let Some(before) = before {
        page.push_str(&format!(",\"before\":{}", serde_json::to_string(&before)?));
    }
    page.push_str(&format!(
        ",\"entries\":{},\"generation\":{}",
        state.next_entry - 1,
        state.generation
    ));
    if let Some(limit) = store.session_history_limit_in(conn, id)? {
        page.push_str(&format!(",\"limit\":{limit}"));
    }
    page.push('}');
    Ok(EntryRead::Page(page))
}

/// A page's groups, oldest first, each as its items' JSON.
struct PageGroups {
    groups: VecDeque<Vec<String>>,
    cursors: VecDeque<Option<String>>,
    bytes: usize,
    budget: usize,
    /// Groups were left out for the budget.
    dropped: bool,
}

impl PageGroups {
    /// Add the next group; then leave out the oldest while the page is
    /// past its budget, never the newest.
    fn push(&mut self, items: Vec<String>, cursor: Option<String>) {
        if items.is_empty() {
            return;
        }
        self.bytes += items.iter().map(String::len).sum::<usize>();
        self.groups.push_back(items);
        self.cursors.push_back(cursor);
        while self.bytes > self.budget && self.groups.len() > 1 {
            let oldest = self.groups.pop_front().unwrap_or_default();
            self.cursors.pop_front();
            self.bytes -= oldest.iter().map(String::len).sum::<usize>();
            self.dropped = true;
        }
    }
}

/// Items as a page sends them: overlaid, as JSON text.
fn written(store: &Store, id: &str, items: Vec<Item>) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(items.len());
    for mut item in items {
        overlay(store, id, &mut item)?;
        out.push(serde_json::to_string(&item)?);
    }
    Ok(out)
}

/// `GET /api/view/sessions/{id}/turns/{turn_id}` (plan 4a-i's hand-off;
/// frontend §6.1 "send again"): the prompt of a turn of the session that
/// was not delivered, as a `turn_not_delivered` marker's `about_turn`
/// names it. 404 for any other turn: one that was delivered is its
/// `user_turn` item.
async fn undelivered_turn(State(state): State<AppState>, Path((id, turn_id)): Path<(String, String)>) -> Response {
    // Before anything else, as every route of a session's (A1).
    match state.store.find_session_item(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(err) => return internal(err),
    }
    let content = match state.store.undelivered_turn(&id, &turn_id) {
        Ok(Some(content)) => content,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "not_found",
                "no turn of this session went undelivered",
            );
        }
        Err(err) => return internal(err),
    };
    // Whole, as stored: a prompt sent again is the one written (the
    // security review's B-4). The prompt route bounded it when it came.
    let Ok(mut content): Result<Vec<hennery_proto::rest::StoredBlock>, _> = serde_json::from_str(&content) else {
        return internal(anyhow::anyhow!("turn {turn_id} holds content that is not a prompt's"));
    };
    content.retain(|block| !matches!(block, hennery_proto::rest::StoredBlock::PluginContext { .. }));
    Json(TurnContent { turn_id, content }).into_response()
}

/// Where the group `turn` names starts: its turn's `user_turn`, or for a
/// group keyed by its event (`event-<id>`, `group_key`), that event.
fn turn_start(store: &Store, id: &str, turn: &str) -> Result<Option<i64>> {
    if let Some(start) = store.turn_start(id, turn)? {
        return Ok(Some(start));
    }
    let Some(event_id) = turn.strip_prefix("event-").and_then(|n| n.parse::<i64>().ok()) else {
        return Ok(None);
    };
    let (start, turn_id) = store.group_start_at(id, event_id)?;
    Ok((start > 0 && start == event_id && group_key(start, turn_id.as_deref()) == turn).then_some(start))
}

/// The fold's `answerable` input: none. A question's `answerable` is the
/// overlay's alone (`overlay`), read from its record as the item is sent,
/// after every event it shows has been read (4a-i's hand-off). Every
/// change to what decides it (the question's state, an answer queued) is
/// written with a question event in the same transaction, so the version
/// the overlay raises it to is that event's (the answerable pair: one
/// verified line instead of two equal ones).
fn unanswerable(_: &str) -> bool {
    false
}

/// A question item as the store's record has it (A4; the review's A-8):
/// its state, never going back, and `answerable` the server's, decided
/// here only. A change raises its version to the question's last event,
/// never lowers it. Without a record (none exists for a question the fold
/// holds, short of a delete racing the read) it stays as folded: not
/// answerable.
fn overlay(store: &Store, id: &str, item: &mut Item) -> Result<()> {
    let Body::Question(question) = &item.body else {
        return Ok(());
    };
    if let Some(mut current) = store.question_snapshot(id, &question.pending_id)? {
        // The record knows no entry: the item's stays (a page numbers it).
        current.entry = item.entry;
        *item = current;
    }
    Ok(())
}

/// `overlay` on the caller's connection, in the caller's transaction.
pub(crate) fn overlay_in(store: &Store, conn: &rusqlite::Connection, id: &str, item: &mut Item) -> Result<()> {
    let Body::Question(question) = &item.body else {
        return Ok(());
    };
    if let Some(mut current) = store.question_snapshot_in(conn, id, &question.pending_id)? {
        current.entry = item.entry;
        *item = current;
    }
    Ok(())
}

/// A question asked before the events a fold has, as the store holds it
/// (A4; the review's A-8): in the group its `pending_opened` is in, with
/// that event's time, at the version of its last event. `None` without a
/// record or that event, and for an id no fold would give an item.
fn stored_question(store: &Store, id: &str, pending_id: &str) -> Result<Option<Item>> {
    store.question_snapshot(id, pending_id)
}

/// Whether a pending id is one the fold makes an item of: not empty, and
/// within `ID_MAX_BYTES` (4a-i's caps). One it refuses is never shown, nor
/// counted (the plan review's 5).
fn shown(pending_id: &str) -> bool {
    !pending_id.is_empty() && pending_id.len() <= ID_MAX_BYTES
}

/// `GET /api/stream/view/sessions/{id}`'s query.
#[derive(Deserialize)]
struct StreamParams {
    after: Option<String>,
}

/// `GET /api/stream/sessions`' query: `hat` scopes `waiting_changed`'s
/// count only; every session's upserts are sent.
#[derive(Deserialize)]
struct ListStreamParams {
    after: Option<String>,
    hat: Option<String>,
}

/// Where a stream resumes: `Last-Event-ID`, else `?after=` (the review's
/// A-1). A header decides when it is there, readable or not.
fn stream_anchor(headers: &HeaderMap, params: StreamParams) -> Option<String> {
    match headers.get("last-event-id") {
        Some(value) => Some(value.to_str().unwrap_or_default().to_string()),
        None => params.after,
    }
}

/// The revision `anchor` names, if it is of this process's epoch.
fn revision_of(anchor: Option<&str>) -> Option<i64> {
    let (anchor_epoch, revision) = parse_anchor(anchor?)?;
    (anchor_epoch == epoch()).then_some(revision)
}

/// A session's item page and item stream's epoch: this process's, and
/// the generation of the session's transcript index. The index built
/// again (a root learnt late, `reset_index_in`) is a new epoch for the
/// session: an anchor from before it is `resync_required`, since the
/// entries a client holds may read differently now, and the page it
/// reads then carries the new one. A session with no index yet gets its
/// state row at generation 1 (`Store::index_generation`): the first
/// build is no such change.
fn item_epoch(generation: i64) -> String {
    format!("{}.{generation}", epoch())
}

/// The revision `anchor` names, if it is of this process's epoch and the
/// session's index generation (`item_epoch`).
fn item_revision_of(anchor: Option<&str>, generation: i64) -> Option<i64> {
    let (anchor_epoch, revision) = parse_anchor(anchor?)?;
    (anchor_epoch == item_epoch(generation)).then_some(revision)
}

/// An SSE stream of what `rx` gets, until the collector shuts down or the
/// operator's session that opened it ends (3b decision 7). Its task sees
/// `rx` dropped then, and ends.
fn sse(state: &AppState, operator_session: Authenticated, rx: mpsc::Receiver<Queued>) -> Response {
    let stream = delivered(rx)
        .take_until(state.shutdown.clone().cancelled_owned())
        .take_until(hennery_kernel::auth::session_ended(
            state.operator.clone(),
            operator_session,
        ));
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

/// The queue's messages as the response takes them: each gives its room
/// back as it leaves.
fn delivered(rx: mpsc::Receiver<Queued>) -> impl futures::Stream<Item = Result<Event, Infallible>> {
    ReceiverStream::new(rx).map(|(message, _room)| Ok::<_, Infallible>(message))
}

/// An SSE message, with what it weighs.
struct Out {
    event: Event,
    bytes: usize,
}

impl Out {
    /// The message `kind` with `data`.
    fn new(kind: &str, data: String) -> Self {
        let bytes = kind.len() + data.len();
        Self {
            event: Event::default().event(kind).data(data),
            bytes,
        }
    }
}

fn resync() -> Out {
    Out::new("resync_required", "{}".into())
}

/// A message in the queue, and the room it takes there.
type Queued = (Event, OwnedSemaphorePermit);

/// The sending end of a stream's queue, bounded by `QUEUE_DEPTH` messages
/// and by bytes (the security review's B-7): a message waits for its room,
/// so a slow client holds its producer, not more memory.
struct Outbox {
    tx: mpsc::Sender<Queued>,
    room: Arc<Semaphore>,
    cap: usize,
}

impl Outbox {
    /// A queue of `cap` bytes, and its receiving end.
    fn new(cap: usize) -> (Self, mpsc::Receiver<Queued>) {
        let (tx, rx) = mpsc::channel(QUEUE_DEPTH);
        let outbox = Self {
            tx,
            room: Arc::new(Semaphore::new(cap)),
            cap,
        };
        (outbox, rx)
    }

    /// Queue `out` once it has room: its bytes, or the whole queue for one
    /// heavier, which then goes alone. Whether the stream still has a
    /// reader.
    async fn send(&self, out: Out) -> bool {
        let need = out.bytes.clamp(1, self.cap) as u32;
        let room = tokio::select! {
            room = self.room.clone().acquire_many_owned(need) => room,
            () = self.tx.closed() => return false,
        };
        let Ok(room) = room else { return false };
        self.tx.send((out.event, room)).await.is_ok()
    }

    /// Ready once the reader is gone.
    async fn closed(&self) {
        self.tx.closed().await;
    }
}

/// Send `messages`, only the last carrying `id` (the review's A-3: a
/// client that keeps the id has had every upsert up to it). Whether the
/// stream still has a reader.
async fn send_burst(tx: &Outbox, messages: Vec<Out>, id: String) -> bool {
    let last = messages.len().saturating_sub(1);
    for (at, mut message) in messages.into_iter().enumerate() {
        if at == last {
            message.bytes += id.len();
            message.event = message.event.id(id.clone());
        }
        if !tx.send(message).await {
            return false;
        }
    }
    true
}

/// The last message of an item stream whose session was deleted (plan
/// 9a; the security review's B-3), with no id: there is nothing to resume.
fn removed(session_id: &str) -> Result<Out> {
    let gone = SessionRemoved {
        session_id: session_id.to_string(),
    };
    Ok(Out::new("session_removed", serde_json::to_string(&gone)?))
}

/// `GET /api/stream/view/sessions/{id}` (A5): SSE `item`, one whole item
/// each, from the anchor on; `resync_required` when it cannot resume
/// there. Every burst's last message carries `<epoch>:<cursor>`.
async fn item_stream(
    State(state): State<AppState>,
    Extension(operator_session): Extension<Authenticated>,
    Path(id): Path<String>,
    Query(params): Query<StreamParams>,
    headers: HeaderMap,
) -> Response {
    // Before anything else: a session that is not the owner's answers 404
    // having read no event (A1).
    match state.store.find_session_item(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(err) => return internal(err),
    }
    let anchor = stream_anchor(&headers, params);
    // Before any event is read: one stored after the reads rings it.
    let doorbell = state.hub.subscribe();
    let (tx, rx) = Outbox::new(QUEUE_BYTES);
    let mut items = ItemStream::new(state.store.clone(), id);
    tokio::spawn(async move {
        if let Err(err) = items.run(anchor.as_deref(), doorbell, &tx).await {
            tracing::error!(error = %err, session_id = %items.id, "item stream ended");
        }
    });
    sse(&state, operator_session, rx)
}

/// A stream's fold reads an item its window let go from the transcript
/// index, as the index has it: caught up to before the event at hand
/// (`before`) first, and when the index is ahead of the stream (both are
/// rung by the hub) as it stands past there, which the fold sends so and
/// skips the item's events up to (the client takes the newer version
/// either way), rather than fold the turn again from its events under the
/// store's lock. One the index says this or a later event made is not
/// there yet. One the index cannot read sets `resync`, and the stream
/// resyncs rather than send a wrong item.
struct StreamHydrate {
    store: Arc<Store>,
    id: String,
    /// The event being applied: the item is wanted as of before it.
    before: Arc<std::sync::atomic::AtomicI64>,
    resync: Arc<std::sync::atomic::AtomicBool>,
}

impl Hydrate for StreamHydrate {
    fn hydrate(&self, item_id: &str) -> Option<(Item, Vec<u8>)> {
        use std::sync::atomic::Ordering;
        let before = self.before.load(Ordering::Relaxed);
        let read = || -> Result<Option<(Item, Vec<u8>)>> {
            let indexed_to = self.store.index_state(&self.id)?.map_or(0, |state| state.indexed_to);
            if indexed_to < before - 1 {
                self.store.catch_up(&self.id)?;
            }
            let Some(indexed) = self.store.indexed_item(&self.id, item_id)? else {
                return Ok(None);
            };
            if indexed.first_event_id >= before {
                return Ok(None);
            }
            Ok(Some((indexed.item, indexed.terminal_bytes)))
        };
        match read() {
            Ok(kept) => kept,
            Err(err) => {
                tracing::warn!(session = %self.id, "an item stream cannot read {item_id} back: {err:#}");
                self.resync.store(true, Ordering::Relaxed);
                None
            }
        }
    }
}

/// Where a resume is, for `ItemStream::resume_between`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resume {
    Begun,
    Read,
}

/// One item stream's state (A6): the fold of the session's current group
/// within a window (`Window::DEFAULT`, items it let go read back from
/// the index), and what it has read but not yet sent.
struct ItemStream {
    store: Arc<Store>,
    id: String,
    fold: Fold<StreamHydrate>,
    /// The event the fold is applying (`StreamHydrate::before`).
    applying: Arc<std::sync::atomic::AtomicI64>,
    /// The fold could not read an item back as it stood: resync.
    unreadable: Arc<std::sync::atomic::AtomicBool>,
    /// The last event read: every upsert of the events up to it is sent
    /// or held.
    cursor: i64,
    /// Where the fold's current group starts.
    group_start: i64,
    /// Questions asked in an earlier group whose events came since the
    /// last send: their items are the store's.
    outside: Vec<String>,
    /// An item changed since the last send by something other than a
    /// message or thought chunk: send now.
    urgent: bool,
    /// A message or thought chunk changed an item since the last send.
    chunks: bool,
    /// When the stream began to hold those chunks' items.
    held: Option<Instant>,
    /// The session was deleted: what was read is sent, then
    /// `session_removed`, and the stream ends.
    deleted: bool,
    /// The catalogue changed since the last send (`changes_catalogue`):
    /// `catalog_changed` ends the next burst (frontend §4.1).
    catalog: bool,
    queue: bool,
    /// More questions of earlier groups changed since the last send than
    /// `GROUP_MAX_QUESTIONS`: the stream resyncs rather than leave any out
    /// (the security review's B-2).
    overflow: bool,
    /// The most items the fold held at once during the resume (`Fold::held`,
    /// after each batch): the window and a batch at most, whatever the
    /// turn's length.
    peak_held: usize,
    /// The index's generation the stream knows: one that moved on at a
    /// `session_started` means a root learnt late changed how what was
    /// sent reads (`root_changes_reading`), and the stream resyncs.
    generation: Option<i64>,
}

impl ItemStream {
    fn new(store: Arc<Store>, id: String) -> Self {
        let applying = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let unreadable = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hydrate = StreamHydrate {
            store: store.clone(),
            id: id.clone(),
            before: applying.clone(),
            resync: unreadable.clone(),
        };
        Self {
            store,
            id,
            fold: Fold::windowed(Window::DEFAULT, hydrate),
            applying,
            unreadable,
            cursor: 0,
            group_start: 0,
            outside: Vec::new(),
            urgent: false,
            chunks: false,
            held: None,
            deleted: false,
            catalog: false,
            queue: false,
            overflow: false,
            peak_held: 0,
            generation: None,
        }
    }

    async fn run(
        &mut self,
        anchor: Option<&str>,
        mut doorbell: broadcast::Receiver<EventDto>,
        tx: &Outbox,
    ) -> Result<()> {
        let mut scope_revision = self.store.view_scope_revision()?;
        if self.store.session_scope_frozen(&self.id)? {
            tx.send(removed(&self.id)?).await;
            return Ok(());
        }
        let Some(burst) = self.resume(anchor, RESUME_MAX_BYTES)? else {
            // Sent once, then the stream ends; a reader gone is no error.
            tx.send(resync()).await;
            return Ok(());
        };
        if !burst.is_empty() && !send_burst(tx, burst, self.anchor_now()).await {
            return Ok(());
        }
        if self.deleted {
            tx.send(removed(&self.id)?).await;
            return Ok(());
        }
        let mut scope_tick = tokio::time::interval(Duration::from_secs(1));
        scope_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let flush_at = self.held.map(|held| held + COALESCE);
            tokio::select! {
                () = tx.closed() => return Ok(()),
                _ = scope_tick.tick() => {
                    let current = self.store.view_scope_revision()?;
                    if current != scope_revision {
                        if self.store.session_scope_frozen(&self.id)? {
                            tx.send(removed(&self.id)?).await;
                            return Ok(());
                        }
                        scope_revision = current;
                    }
                },
                rung = doorbell.recv() => match rung {
                    Ok(event) if event.session_id != self.id => continue,
                    // Lagged: whatever it skipped is in the store.
                    Ok(_) | Err(RecvError::Lagged(_)) => {
                        if !self.catch_up(tx).await? {
                            return Ok(());
                        }
                        if self.overflow {
                            tx.send(resync()).await;
                            return Ok(());
                        }
                        // Deleted (plan 9a): what is held goes now, then
                        // `session_removed`, and the stream ends.
                        if self.deleted {
                            if self.send(tx).await? {
                                tx.send(removed(&self.id)?).await;
                            }
                            return Ok(());
                        }
                    }
                    Err(RecvError::Closed) => return Ok(()),
                },
                () = sleep_until(flush_at), if flush_at.is_some() => {
                    if !self.send(tx).await? {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Fold from the start of the group holding the event after `anchor`'s
    /// revision to the session's revision: the items changed past the
    /// anchor, each once, as they stand, and the questions of earlier
    /// groups whose events came since, from the store. `None`: no anchor,
    /// another epoch (this process's or the index's generation,
    /// `item_epoch`), an index begun anew while this read, a revision the
    /// session never reached, or more than a resume sends.
    fn resume(&mut self, anchor: Option<&str>, budget: usize) -> Result<Option<Vec<Out>>> {
        self.resume_between(anchor, budget, |_| {})
    }

    /// `resume`, with `between` run after the generation was read (`Begun`)
    /// and after the history was (`Read`).
    fn resume_between(
        &mut self,
        anchor: Option<&str>,
        budget: usize,
        mut between: impl FnMut(Resume),
    ) -> Result<Option<Vec<Out>>> {
        let generation = self.index_generation()?;
        self.generation = Some(generation);
        between(Resume::Begun);
        let revision = self.store.revision(&self.id)?;
        let Some(after) = item_revision_of(anchor, generation).filter(|after| *after <= revision) else {
            return Ok(None);
        };
        let (events, groups) = self
            .store
            .count_after(&self.id, after, RESUME_MAX_EVENTS, RESUME_MAX_GROUPS)?;
        if events > RESUME_MAX_EVENTS || groups > RESUME_MAX_GROUPS {
            return Ok(None);
        }
        let first = self
            .store
            .first_event_after(&self.id, after)?
            .filter(|first| *first <= revision)
            .unwrap_or(revision);
        (self.group_start, _) = self.store.group_start_at(&self.id, first)?;
        let window = self.group_start;
        self.cursor = window - 1;
        // Batch by batch (the security review's B-1): what changed, and
        // what the window let go changed, is taken after every batch and
        // at a group's end, dropped at once when its version is at or
        // before the anchor, else written out, each item once (a later
        // change replaces the message), and counted against `budget`. So
        // a turn of any length is held no further than the fold's window
        // and one batch.
        let mut burst = Burst {
            messages: Vec::new(),
            sent: HashMap::new(),
            bytes: 0,
            budget,
        };
        loop {
            let batch = self.store.events_between(&self.id, self.cursor, revision, BATCH)?;
            let Some(last) = batch.last() else { break };
            self.cursor = last.event_id;
            for event in &batch {
                if event.kind == SESSION_DELETED {
                    self.deleted = true;
                    continue;
                }
                if event.kind == "steering_history_changed" && event.event_id > after {
                    return Ok(None);
                }
                self.catalog |= event.event_id > after && changes_catalogue(event);
                self.queue |= event.event_id > after && event.kind == "queue_changed";
                if event.kind == "user_turn" {
                    if !self.take_changed(after, &mut burst)? {
                        return Ok(None);
                    }
                    self.group_start = event.event_id;
                }
                self.fold_event(event);
                if self.unreadable.load(std::sync::atomic::Ordering::Relaxed) {
                    return Ok(None);
                }
            }
            self.peak_held = self.peak_held.max(self.fold.held());
            if !self.take_changed(after, &mut burst)? {
                return Ok(None);
            }
        }
        self.cursor = self.cursor.max(revision);
        let mut stored = 0;
        for pending_id in self.store.pending_touched_after(&self.id, after)? {
            // One asked in the window is the fold's (or was elided there),
            // as is one of an earlier group the fold read back from the
            // index and sent.
            if burst.sent.contains_key(&question_id(&pending_id)) {
                continue;
            }
            let opened = self.store.pending_opened_at(&self.id, &pending_id)?;
            if opened.is_none_or(|(opened, _)| opened >= window) {
                continue;
            }
            if let Some(item) = stored_question(&self.store, &self.id, &pending_id)?
                && item.version > after
            {
                // Never one left out (the security review's B-2).
                if stored == GROUP_MAX_QUESTIONS {
                    return Ok(None);
                }
                stored += 1;
                if !burst.add(self.messages(vec![item])?) {
                    return Ok(None);
                }
            }
        }
        // Once, after the items, if the window changed it past the anchor.
        if std::mem::take(&mut self.catalog)
            && let Some(message) = self.catalog_changed()?
            && !burst.add(vec![message])
        {
            return Ok(None);
        }
        if std::mem::take(&mut self.queue) && !burst.add(self.queue_changed()?) {
            return Ok(None);
        }
        between(Resume::Read);
        // Begun anew since the generation was read: what was read may be
        // of the new one, and what changed before the anchor is not in it.
        // For a root learnt after this, its `session_started` is past the
        // cursor, and `apply` looks again there.
        if !self.store.index_generation_stands(&self.id, generation)? {
            return Ok(None);
        }
        Ok(Some(burst.messages))
    }

    /// Take what the fold changed, drop what stood changed at or before
    /// the anchor, and write the rest into the burst. Whether the burst is
    /// still within its budget.
    fn take_changed(&mut self, after: i64, burst: &mut Burst) -> Result<bool> {
        let changed: Vec<Item> = self
            .fold
            .take()
            .into_iter()
            .filter(|item| item.version > after)
            .collect();
        burst.add_items(self, changed)
    }

    /// Both lists: a due turn leaves the one for the other in one step.
    fn queue_changed(&self) -> Result<Vec<Out>> {
        Ok(vec![
            Out::new(
                "queue_changed",
                serde_json::to_string(&self.store.operator_prompt_queue(&self.id)?)?,
            ),
            Out::new(
                "scheduled_changed",
                serde_json::to_string(&self.store.scheduled_turns(&self.id)?)?,
            ),
        ])
    }

    /// SSE `catalog_changed`: the session's whole catalogue as it stands
    /// (as `GET /api/sessions/{id}/catalog` serves it); `None` once the
    /// session is gone.
    fn catalog_changed(&self) -> Result<Option<Out>> {
        let Some(catalog) = self.store.catalog(&self.id)? else {
            return Ok(None);
        };
        Ok(Some(Out::new("catalog_changed", serde_json::to_string(&catalog)?)))
    }

    /// Read and apply every event past the cursor, a batch at a time,
    /// sending after a batch that changed anything but chunks. Whether the
    /// stream still has a reader.
    async fn catch_up(&mut self, tx: &Outbox) -> Result<bool> {
        loop {
            let batch = self.store.events_between(&self.id, self.cursor, i64::MAX, BATCH)?;
            if batch.is_empty() {
                break;
            }
            for event in &batch {
                // A new group: the ended one's changes are sent first, so
                // the fold holds no more than one group's (plan 4a-i
                // decision 12). Every event up to the cursor is applied.
                if event.kind == "user_turn" && (self.urgent || self.chunks) && !self.send(tx).await? {
                    return Ok(false);
                }
                self.apply(event)?;
                if self.overflow {
                    return Ok(true);
                }
            }
            if self.urgent && !self.send(tx).await? {
                return Ok(false);
            }
        }
        // Only chunks since the last send: their items are held, from the
        // first read, for at most `COALESCE`.
        if self.chunks && self.held.is_none() {
            self.held = Some(Instant::now());
        }
        Ok(true)
    }

    fn apply(&mut self, event: &EventDto) -> Result<()> {
        if event.kind == SESSION_DELETED {
            self.cursor = event.event_id;
            self.deleted = true;
            return Ok(());
        }
        if event.kind == "steering_history_changed" {
            self.overflow = true;
            return Ok(());
        }
        if event.kind == "session_started" {
            let generation = self.index_generation()?;
            if self.generation.is_some_and(|known| known != generation) {
                self.overflow = true;
                return Ok(());
            }
            self.generation = Some(generation);
        }
        let changed = self.fold_event(event);
        if self.unreadable.load(std::sync::atomic::Ordering::Relaxed) {
            self.overflow = true;
            return Ok(());
        }
        self.cursor = event.event_id;
        if event.kind == "queue_changed" {
            self.queue = true;
            self.urgent = true;
        }
        if changes_catalogue(event) {
            self.catalog = true;
            self.urgent = true;
        }
        if event.kind == "user_turn" {
            self.group_start = event.event_id;
        }
        if changed {
            if is_chunk(event) {
                self.chunks = true;
            } else {
                self.urgent = true;
            }
        }
        // A question of an earlier group the fold could not read back
        // from the index: its item is the store's. One of this group that
        // is not in the fold was elided.
        if let Some(pending_id) = question_event(event)
            && shown(pending_id)
            && !self.fold.touched().contains(&question_id(pending_id))
            && self.fold.current().get(&question_id(pending_id)).is_none()
            && !self.outside.iter().any(|p| p == pending_id)
            && self
                .store
                .pending_opened_at(&self.id, pending_id)?
                .is_some_and(|(opened, _)| opened < self.group_start)
        {
            // Never one left out (the security review's B-2).
            if self.outside.len() == GROUP_MAX_QUESTIONS {
                self.overflow = true;
                return Ok(());
            }
            self.outside.push(pending_id.to_string());
            self.urgent = true;
        }
        Ok(())
    }

    /// The index's generation now, 0 before its first batch.
    fn index_generation(&self) -> Result<i64> {
        self.store.index_generation(&self.id)
    }

    /// Where the stream stands, `<epoch>.<generation>:<cursor>`
    /// (`item_epoch`): every burst's last message carries it.
    fn anchor_now(&self) -> String {
        anchor(&item_epoch(self.generation.unwrap_or_default()), self.cursor)
    }

    /// Apply one event to the fold, the fold's reads back as of before
    /// it. Whether it made or changed an item; the caller checks
    /// `unreadable` after it.
    fn fold_event(&mut self, event: &EventDto) -> bool {
        self.applying
            .store(event.event_id, std::sync::atomic::Ordering::Relaxed);
        self.fold.apply(event, &unanswerable)
    }

    /// Send what changed since the last send: the fold's items, the held
    /// chunks' first, and the outside questions. Whether the stream still
    /// has a reader.
    async fn send(&mut self, tx: &Outbox) -> Result<bool> {
        let mut changed = Changed::default();
        changed.extend(self.fold.take());
        for pending_id in std::mem::take(&mut self.outside) {
            if let Some(item) = stored_question(&self.store, &self.id, &pending_id)? {
                changed.upsert(item);
            }
        }
        self.urgent = false;
        self.chunks = false;
        self.held = None;
        let mut messages = self.messages(changed.items)?;
        // After the burst's items, so only the burst's last message has
        // the id.
        if std::mem::take(&mut self.catalog)
            && let Some(message) = self.catalog_changed()?
        {
            messages.push(message);
        }
        if std::mem::take(&mut self.queue) {
            messages.extend(self.queue_changed()?);
        }
        if messages.is_empty() {
            return Ok(true);
        }
        Ok(send_burst(tx, messages, self.anchor_now()).await)
    }

    /// Each item as an SSE `item`, its question overlaid with the store's
    /// record.
    fn messages(&self, items: Vec<Item>) -> Result<Vec<Out>> {
        let mut out = Vec::with_capacity(items.len());
        for mut item in items {
            overlay(&self.store, &self.id, &mut item)?;
            out.push(Out::new("item", serde_json::to_string(&item)?));
        }
        Ok(out)
    }
}

/// What a resume sends, as it is written, and its budget.
struct Burst {
    messages: Vec<Out>,
    /// The items the fold gave, by id: where each one's message is.
    sent: HashMap<String, usize>,
    bytes: usize,
    budget: usize,
}

impl Burst {
    /// Add the fold's `items` as `stream` writes them out, an item given
    /// before replaced where it was (the client takes the newer version
    /// either way); whether the burst is still within its budget.
    fn add_items(&mut self, stream: &ItemStream, items: Vec<Item>) -> Result<bool> {
        for item in items {
            let id = item.id.clone();
            let message = stream.messages(vec![item])?.pop().expect("one item, one message");
            match self.sent.get(&id) {
                Some(&at) => {
                    self.bytes = self.bytes - self.messages[at].bytes + message.bytes;
                    self.messages[at] = message;
                }
                None => {
                    self.sent.insert(id, self.messages.len());
                    self.bytes += message.bytes;
                    self.messages.push(message);
                }
            }
        }
        Ok(self.bytes <= self.budget)
    }

    /// Add `messages`; whether the burst is still within its budget.
    fn add(&mut self, messages: Vec<Out>) -> bool {
        for message in messages {
            self.bytes += message.bytes;
            self.messages.push(message);
        }
        self.bytes <= self.budget
    }
}

/// `<epoch>:<cursor>`.
fn anchor_now(cursor: i64) -> String {
    anchor(epoch(), cursor)
}

/// Sleep until `at`; never, without one (`select!` skips the branch then).
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// A text chunk: what is held to be merged.
fn is_chunk(event: &EventDto) -> bool {
    event.kind == "acp_update"
        && matches!(
            event
                .body
                .pointer("/payload/update/sessionUpdate")
                .and_then(|k| k.as_str()),
            Some("agent_message_chunk" | "agent_thought_chunk" | "compaction_summary_chunk")
        )
}

/// The question an event of a question's is about.
fn question_event(event: &EventDto) -> Option<&str> {
    matches!(
        event.kind.as_str(),
        "pending_opened"
            | "answer_submitted"
            | "answer_result"
            | "answer_cancelled"
            | "pending_resolved"
            | "pending_cancelled"
    )
    .then(|| event.body.get("pending_id")?.as_str())
    .flatten()
}

/// Items to send, each once, as it last stood, in the order each first
/// came.
#[derive(Default)]
struct Changed {
    items: Vec<Item>,
    at: HashMap<String, usize>,
}

impl Changed {
    fn upsert(&mut self, item: Item) {
        match self.at.get(&item.id) {
            Some(&at) => self.items[at] = item,
            None => {
                self.at.insert(item.id.clone(), self.items.len());
                self.items.push(item);
            }
        }
    }

    fn extend(&mut self, items: impl IntoIterator<Item = Item>) {
        for item in items {
            self.upsert(item);
        }
    }
}

/// `GET /api/stream/sessions` (A8; ACP core §9): SSE `session_upsert`, one
/// summary each, for every session with an event past the anchor, then as
/// events come, and `session_removed` for one deleted (plan 9a);
/// `waiting_changed`, the count of sessions waiting within `?hat=`, after
/// the resume and whenever it changes (4c's request);
/// `resync_required` when it cannot resume there. Every
/// burst's last message carries `<epoch>:<cursor>`, the owner's greatest
/// event id read before it.
async fn list_stream(
    State(state): State<AppState>,
    Extension(operator_session): Extension<Authenticated>,
    Query(params): Query<ListStreamParams>,
    headers: HeaderMap,
) -> Response {
    if let Err(refused) = refuse_empty_hat(params.hat.as_deref()) {
        return refused.into_response();
    }
    let ListStreamParams { after, hat } = params;
    let anchor = stream_anchor(&headers, StreamParams { after });
    let doorbell = state.hub.subscribe();
    let (tx, rx) = Outbox::new(QUEUE_BYTES);
    let store = state.store.clone();
    tokio::spawn(async move {
        if let Err(err) = list_follow(&store, anchor.as_deref(), hat.as_deref(), doorbell, &tx).await {
            tracing::error!(error = %err, "session list stream ended");
        }
    });
    sse(&state, operator_session, rx)
}

async fn list_follow(
    store: &Store,
    anchor: Option<&str>,
    hat: Option<&str>,
    mut doorbell: broadcast::Receiver<EventDto>,
    tx: &Outbox,
) -> Result<()> {
    // Read before the sessions that changed: an event stored between the
    // two is sent now and again later, never missed.
    let mut scope_revision = store.view_scope_revision()?;
    let mut cursor = store.max_event_id()?;
    let Some(after) = revision_of(anchor).filter(|after| *after <= cursor) else {
        tx.send(resync()).await;
        return Ok(());
    };
    // Nothing since: nothing to replay, however old the anchor.
    if after < cursor {
        let cutoff = stamp_ago(LIST_WINDOW);
        if !store.event_ts(after)?.is_some_and(|ts| ts >= cutoff) {
            tx.send(resync()).await;
            return Ok(());
        }
    }
    // What this stream last sent of each session: one equal to it is not
    // sent again.
    let mut sent: HashMap<String, SessionSummary> = HashMap::new();
    // The counts this stream last sent: none yet, so the resume's burst
    // ends with them, whatever changed.
    let mut counted: Option<WaitingChanged> = None;
    let mut changed = store.family_changed_after(after)?;
    loop {
        // Every change to what it counts (an activity, a question's state,
        // a hat, a delete) is written with an event of the session's.
        let count = if counted.is_none() || !changed.is_empty() {
            let counts = store.list_counts(hat)?;
            Some(WaitingChanged {
                count: counts.waiting,
                counts: Some(counts),
                hats_waiting: store.hats_waiting()?,
            })
        } else {
            None
        };
        let mut messages = Vec::new();
        for session_id in changed {
            let Some(summary) = store.family_summary(&session_id)? else {
                // Deleted (plan 9a; ACP core §9): its tombstone. It has
                // no event after its `session_deleted` (triggers refuse
                // them), so this is sent once, or twice when the delete
                // is committed between the cursor's read and this round's
                // (the re-confirmation's 1): a keyed delete, which a
                // client applies again harmlessly. A session neither
                // listed nor a tombstone is not the owner's to name.
                if store.session_host(&session_id)?.is_some() {
                    messages.push(removed(&session_id)?);
                }
                continue;
            };
            if sent
                .get(&session_id)
                .is_some_and(|previous| same_summary(previous, &summary))
            {
                continue;
            }
            messages.push(Out::new("session_upsert", serde_json::to_string(&summary)?));
            sent.insert(session_id, summary);
        }
        // Last, so it carries the id when it is sent: the count as of the
        // cursor.
        if let Some(count) = count.filter(|count| counted.as_ref() != Some(count)) {
            messages.push(Out::new("waiting_changed", serde_json::to_string(&count)?));
            counted = Some(count);
        }
        if !messages.is_empty() && !send_burst(tx, messages, anchor_now(cursor)).await {
            return Ok(());
        }
        // The next event, of any session's; a lag or a delete reads now,
        // anything else after the hold.
        let held = tokio::select! {
            () = tx.closed() => return Ok(()),
            // Routing transitions also occur on deadlines and acknowledgements,
            // without a host fact to ring the hub. Read their durable events.
            () = tokio::time::sleep(Duration::from_secs(1)) => false,
            rung = doorbell.recv() => match rung {
                Err(RecvError::Closed) => return Ok(()),
                Err(RecvError::Lagged(_)) => false,
                Ok(event) => event.kind != SESSION_DELETED,
            },
        };
        if held && !hold(&mut doorbell, tx).await {
            return Ok(());
        }
        let max = store.max_event_id()?;
        let scope = store.view_scope_revision()?;
        changed = if max > cursor || scope != scope_revision {
            store.family_changes_after(cursor, scope != scope_revision)?
        } else {
            Vec::new()
        };
        scope_revision = scope;
        cursor = cursor.max(max);
    }
}

/// A snapshot's read anchor may advance without any displayed fact changing.
/// Keep the stream's existing deduplication while still comparing every fact.
fn same_summary(previous: &SessionSummary, current: &SessionSummary) -> bool {
    let mut previous = previous.clone();
    if let (Some(before), Some(after)) = (&mut previous.work, &current.work) {
        before.revision = after.revision;
    }
    previous == *current
}

/// The list stream's hold (`LIST_COALESCE`): the rings meanwhile are
/// absorbed; it ends early on a lag or a delete, which are read now.
/// Whether the stream still has a reader.
async fn hold(doorbell: &mut broadcast::Receiver<EventDto>, tx: &Outbox) -> bool {
    let until = Instant::now() + LIST_COALESCE;
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(until) => return true,
            () = tx.closed() => return false,
            rung = doorbell.recv() => match rung {
                Err(RecvError::Closed) => return false,
                Err(RecvError::Lagged(_)) => return true,
                Ok(event) if event.kind == SESSION_DELETED => return true,
                Ok(_) => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hennery_view::api::ItemPage;

    /// An item stream's fold holds a window of its group, not the group:
    /// past `WINDOW_MAX_ITEMS` items the oldest leave it, every one of
    /// them having been handed out to send.
    #[test]
    fn an_item_stream_holds_a_window_of_its_group() {
        let (_dir, state, _) = stream_state();
        let mut stream = ItemStream::new(state.store.clone(), "s".into());
        let event = |id: i64, kind: &str, body: serde_json::Value| EventDto {
            event_id: id,
            session_id: "s".into(),
            host_seq: None,
            kind: kind.into(),
            body,
            ts: "2026-10-01T00:00:00.000Z".into(),
        };
        stream
            .apply(&event(
                1,
                "user_turn",
                serde_json::json!({"turn_id": "t1", "content": [{"type": "text", "text": "go"}]}),
            ))
            .unwrap();
        let made = hennery_view::cap::WINDOW_MAX_ITEMS as i64 * 3;
        let mut sent = 0;
        for n in 0..made {
            stream
                .apply(&event(
                    n + 2,
                    "acp_update",
                    serde_json::json!({"kind": "acp_update", "indexed": {}, "payload": {"sessionId": "a", "update": {
                        "sessionUpdate": "tool_call", "toolCallId": format!("c{n}"), "title": "Run", "status": "completed"}}}),
                ))
                .unwrap();
            assert!(stream.fold.current().len() <= hennery_view::cap::WINDOW_MAX_ITEMS);
            if n % 100 == 99 {
                sent += stream.fold.take().len();
            }
        }
        sent += stream.fold.take().len();
        // The prompt and every call, each handed out once.
        assert_eq!(sent as i64, made + 1);
        assert!(!stream.overflow);
    }

    fn stream_state() -> (tempfile::TempDir, AppState, Authenticated) {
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
        (dir, state, authenticated)
    }

    #[tokio::test]
    async fn item_stream_disables_proxy_buffering() {
        let (_dir, state, authenticated) = stream_state();
        let response = item_stream(
            State(state),
            Extension(authenticated),
            Path("s".into()),
            Query(StreamParams { after: None }),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/event-stream");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        assert_eq!(response.headers().get("x-accel-buffering").unwrap(), "no");
    }

    #[tokio::test]
    async fn list_stream_disables_proxy_buffering() {
        let (_dir, state, authenticated) = stream_state();
        let response = list_stream(
            State(state),
            Extension(authenticated),
            Query(ListStreamParams { after: None, hat: None }),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/event-stream");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        assert_eq!(response.headers().get("x-accel-buffering").unwrap(), "no");
    }

    /// A store with the owner's session `s`, and a connection to write its
    /// events as ingest would.
    fn store() -> (tempfile::TempDir, Arc<Store>, rusqlite::Connection) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let store = Arc::new(Store::open(&db).unwrap());
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO sessions(id, host_id, agent, cwd, lifecycle, created_at, last_event_at, owner_id)
             VALUES ('s', 'host-1', 'fake', '/tmp', 'active', '2026-10-01T00:00:00.000Z',
                     '2026-10-01T00:00:00.000Z', ?1)",
            [store.owner_id()],
        )
        .unwrap();
        (dir, store, conn)
    }

    fn write(conn: &rusqlite::Connection, store: &Store, kind: &str, body: serde_json::Value) -> EventDto {
        conn.execute(
            "INSERT INTO events(session_id, host_seq, kind, body, ts, owner_id)
             VALUES ('s', NULL, ?1, ?2, '2026-10-01T00:00:00.000Z', ?3)",
            rusqlite::params![kind, body.to_string(), store.owner_id()],
        )
        .unwrap();
        EventDto {
            event_id: conn.last_insert_rowid(),
            session_id: "s".into(),
            host_seq: None,
            kind: kind.into(),
            body,
            ts: String::new(),
        }
    }

    #[test]
    fn updated_plan_appears_on_the_latest_entry_page_and_preserves_earlier_turns() {
        use serde_json::json;

        let (_dir, store, conn) = store();
        let update = |step| {
            write(
                &conn,
                &store,
                "acp_update",
                json!({
                    "kind":"acp_update","indexed":{"acp_protocol":2},"payload":{"sessionId":"root",
                    "update":{"sessionUpdate":"plan_update","plan":{"planId":"p","entries":[{"content":step}]}}}
                }),
            )
        };
        write(&conn, &store, "user_turn", json!({"turn_id":"t1","content":[]}));
        update("old step");
        for turn_id in ["t2", "t3", "t4", "t5"] {
            write(&conn, &store, "user_turn", json!({"turn_id":turn_id,"content":[]}));
        }
        update("new step");
        assert!(store.catch_up("s").unwrap().done);
        let last = store.entries_before("s", None, 2).unwrap();
        assert_eq!(last[0].item.turn_id.as_deref(), Some("t5"));
        assert_eq!(
            serde_json::to_value(&last[0].item).unwrap()["entries"][0]["content"],
            "new step"
        );
        let all = store.entries_before("s", None, 10).unwrap();
        let old = all
            .iter()
            .find(|entry| entry.item.turn_id.as_deref() == Some("t1") && matches!(entry.item.body, Body::Plan { .. }))
            .unwrap();
        assert_eq!(
            serde_json::to_value(&old.item).unwrap()["entries"][0]["content"],
            "old step"
        );
    }

    #[tokio::test]
    async fn reindex_and_reconnect_apply_plan_removal_and_compaction_across_turns() {
        use hennery_view::Body;
        use serde_json::json;

        let (_dir, store, conn) = store();
        let update = |session, update| {
            write(
                &conn,
                &store,
                "acp_update",
                json!({
                    "kind": "acp_update", "indexed": {"acp_protocol": 2},
                    "payload": {"sessionId": session, "update": update}
                }),
            )
        };
        write(&conn, &store, "user_turn", json!({"turn_id":"t1","content":[]}));
        update(
            "root",
            json!({"sessionUpdate":"plan_update","plan":{"planId":"p","entries":[{"content":"step"}]}}),
        );
        update(
            "root",
            json!({"sessionUpdate":"compaction_update","compactionId":"c","status":"in_progress"}),
        );
        let next = write(&conn, &store, "user_turn", json!({"turn_id":"t2","content":[]}));
        store.catch_up("s").unwrap();
        conn.execute(
            "UPDATE view_index_state SET fold_version = 13 WHERE session_id = 's'",
            [],
        )
        .unwrap();
        update("child", json!({"sessionUpdate":"plan_removed","planId":"p"}));
        update("root", json!({"sessionUpdate":"plan_removed","planId":"p"}));
        update(
            "root",
            json!({"sessionUpdate":"compaction_summary_chunk","compactionId":"c","content":{"type":"text","text":"kept"}}),
        );
        let completed = update(
            "root",
            json!({"sessionUpdate":"compaction_update","compactionId":"c","status":"completed"}),
        );
        assert!(store.catch_up("s").unwrap().done);
        let index = store.index_state("s").unwrap().unwrap();
        assert_eq!((index.fold_version, index.generation), (14, 2));
        let entries = store.entries_before("s", None, 10).unwrap();
        assert!(entries.iter().any(|entry| entry.item.turn_id.as_deref() == Some("t1")
            && matches!(&entry.item.body, Body::Plan { entries, .. } if entries.len() == 1)));
        let cleared = entries
            .iter()
            .find(|entry| {
                entry.item.turn_id.as_deref() == Some("t2")
                    && matches!(&entry.item.body, Body::Plan { entries, .. } if entries.is_empty())
            })
            .unwrap();
        assert!(entries.iter().any(
            |entry| matches!(&entry.item.body, Body::Compaction { summary, .. } if summary == "kept")
                && entry.item.version == completed.event_id
        ));

        let mut stream = ItemStream::new(store.clone(), "s".into());
        let anchor = item_anchor_now(&store, next.event_id - 1);
        let burst = stream.resume(Some(&anchor), RESUME_MAX_BYTES).unwrap().unwrap();
        let response = Sse::new(futures::stream::iter(
            burst
                .into_iter()
                .map(|message| Ok::<_, std::convert::Infallible>(message.event)),
        ))
        .into_response();
        let body = axum::body::to_bytes(response.into_body(), RESUME_MAX_BYTES)
            .await
            .unwrap();
        let sent: Vec<Item> = std::str::from_utf8(&body)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap())
            .collect();
        for entry in entries
            .iter()
            .filter(|entry| entry.item.turn_id.as_deref() == Some("t2"))
        {
            assert!(sent.iter().any(|item| item.id == entry.item.id
                && item.version == entry.item.version
                && item.body == entry.item.body));
        }
        assert!(sent.iter().any(|item| item.id == cleared.item.id));
        assert!(
            sent.iter()
                .all(|item| !matches!(&item.body, Body::Plan { .. }) || item.turn_id.as_deref() == Some("t2"))
        );
        assert!(
            sent.iter()
                .any(|item| matches!(&item.body, Body::Compaction { summary, .. } if summary == "kept"))
        );
    }

    fn tool(call: &str) -> serde_json::Value {
        serde_json::json!({"kind": "acp_update", "indexed": {}, "payload": {"sessionId": "a",
            "update": {"sessionUpdate": "tool_call", "toolCallId": call, "title": "Run", "status": "pending"}}})
    }

    /// 4a-i's whole-branch review: a page past its byte budget leaves out
    /// its oldest groups, never its newest, and says `older`; the groups
    /// left out are the next page's.
    #[test]
    fn a_page_past_its_budget_keeps_its_newest_groups() {
        let (_dir, store, conn) = store();
        for turn in ["t1", "t2", "t3"] {
            write(
                &conn,
                &store,
                "user_turn",
                serde_json::json!({"turn_id": turn, "content": []}),
            );
            let chunk = serde_json::json!({"kind": "acp_update", "indexed": {}, "payload": {"sessionId": "a",
                "update": {"sessionUpdate": "agent_message_chunk",
                           "content": {"type": "text", "text": "x".repeat(1000)}}}});
            write(&conn, &store, "acp_update", chunk);
        }
        let page = |before: Option<&str>, budget: usize| -> ItemPage {
            serde_json::from_str(&read_page(&store, "s", before, 20, budget).unwrap().unwrap()).unwrap()
        };
        let turns = |page: &ItemPage| -> Vec<String> {
            let mut turns: Vec<String> = page.items.iter().filter_map(|i| i.turn_id.clone()).collect();
            turns.dedup();
            turns
        };
        let whole = page(None, usize::MAX);
        let events = store.events("s", 0, 100).unwrap();
        assert_eq!(whole.items, hennery_view::fold(&events, &|_: &str| false));
        assert_eq!(
            (turns(&whole), whole.older),
            (vec!["t1".into(), "t2".into(), "t3".into()], false)
        );
        let weight = |turn: &str| -> usize {
            whole
                .items
                .iter()
                .filter(|i| i.turn_id.as_deref() == Some(turn))
                .map(|i| serde_json::to_string(i).unwrap().len())
                .sum()
        };

        let two = page(None, weight("t2") + weight("t3"));
        assert_eq!((turns(&two), two.older), (vec!["t2".into(), "t3".into()], true));
        assert_eq!(&two.items[..], &whole.items[2..]);
        // The newest group, whatever it weighs.
        let one = page(None, 1);
        assert_eq!((turns(&one), one.older), (vec!["t3".into()], true));
        // What was left out is before the page's first group.
        let rest = page(Some("t2"), usize::MAX);
        assert_eq!((turns(&rest), rest.older), (vec!["t1".into()], false));
    }

    /// Plan 9a: a delete that lands while a page or a resume reads makes
    /// no item, and a resume that reads it ends the stream after what it
    /// read (the routes answer 404 for a tombstone before reading).
    #[tokio::test]
    async fn a_session_deleted_while_read_makes_no_item_and_ends_the_stream() {
        let (_dir, store, conn) = store();
        let start = write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        write(&conn, &store, "acp_update", tool("c1"));
        let deleted = write(&conn, &store, SESSION_DELETED, serde_json::json!({}));
        let page: ItemPage =
            serde_json::from_str(&read_page(&store, "s", None, 20, usize::MAX).unwrap().unwrap()).unwrap();
        let ids: Vec<&str> = page.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["t1:0", "t1:tool:c1"]);

        let (_bell, doorbell) = broadcast::channel(1);
        let (tx, mut rx) = Outbox::new(QUEUE_BYTES);
        let mut items = ItemStream::new(store.clone(), "s".into());
        let anchor = item_anchor_now(&store, start.event_id);
        let task = tokio::spawn(async move { items.run(Some(&anchor), doorbell, &tx).await });
        let sent = item(&mut rx).await;
        assert!(
            sent.contains("t1:tool:c1") && sent.contains(&format!(":{}", deleted.event_id)),
            "{sent}"
        );
        // Then, with no id, the session's removal (the security review's
        // B-3).
        let gone = item(&mut rx).await;
        assert!(
            gone.contains("session_removed")
                && gone.contains(r#"{\"session_id\":\"s\"}"#)
                && !gone.contains(&format!(":{}", deleted.event_id)),
            "{gone}"
        );
        tokio::time::timeout(Duration::from_secs(20), task)
            .await
            .expect("the stream ends")
            .unwrap()
            .unwrap();
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn review_reopened_answer_streams_live_and_resumed_in_both_groups() {
        for earlier_group in [false, true] {
            let (_dir, store, conn) = store();
            write(
                &conn,
                &store,
                "user_turn",
                serde_json::json!({"turn_id":"t1","content":[]}),
            );
            let opened = write(
                &conn,
                &store,
                "pending_opened",
                serde_json::json!({
                    "pending_id":"q", "indexed":{"turn_id":"t1","pending":{"id":"q","kind":"elicitation"}},
                    "payload":{"message":"Choose","requestedSchema":{"type":"object","properties":{}}}
                }),
            );
            conn.execute("INSERT INTO pending(pending_id,session_id,kind,turn_id,payload,state,opened_at,opened_event_id,owner_id)
                VALUES ('q','s','elicitation','t1','{}','open','2026-10-01T00:00:00.000Z',?1,?2)",
                rusqlite::params![opened.event_id,store.owner_id()]).unwrap();
            conn.execute(
                "INSERT INTO answer_queue(pending_id,session_id,request_id,answer,submitted_at,owner_id)
                VALUES ('q','s','r','{}','2026-10-01T00:00:00.000Z',?1)",
                [store.owner_id()],
            )
            .unwrap();
            write(&conn, &store, "answer_submitted", serde_json::json!({"pending_id":"q"}));
            if earlier_group {
                write(
                    &conn,
                    &store,
                    "user_turn",
                    serde_json::json!({"turn_id":"t2","content":[]}),
                );
            }
            let cursor = store.max_event_id().unwrap();
            let anchor = item_anchor_now(&store, cursor);
            let (bell, doorbell) = broadcast::channel(10);
            let (tx, mut rx) = Outbox::new(QUEUE_BYTES);
            let mut live = ItemStream::new(store.clone(), "s".into());
            let live_anchor = anchor.clone();
            let task = tokio::spawn(async move { live.run(Some(&live_anchor), doorbell, &tx).await });
            tokio::task::yield_now().await;
            conn.execute(
                "DELETE FROM answer_queue WHERE owner_id=?1 AND pending_id='q'",
                [store.owner_id()],
            )
            .unwrap();
            let event = write(
                &conn,
                &store,
                "answer_cancelled",
                serde_json::json!({"pending_id":"q","reason":"operator_takeover"}),
            );
            bell.send(event.clone()).unwrap();
            let message = item(&mut rx).await;
            assert!(
                message.contains(r#"\"answered\":false"#) && message.contains(r#"\"answerable\":true"#),
                "{message}"
            );
            assert!(
                message.contains(&format!(r#"\"version\":{}"#, event.event_id)),
                "{message}"
            );
            let resumed = ItemStream::new(store.clone(), "s".into())
                .resume(Some(&anchor), usize::MAX)
                .unwrap()
                .unwrap();
            let resumed = texts(&resumed).join(" ");
            assert!(
                resumed.contains(r#"\"answered\":false"#) && resumed.contains(r#"\"answerable\":true"#),
                "{resumed}"
            );
            assert!(
                resumed.contains(&format!(r#"\"version\":{}"#, event.event_id)),
                "{resumed}"
            );
            drop(rx);
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn review_frozen_initial_page_is_not_served() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let store = Store::open(&db).unwrap();
        store.create_session("s", "h", "a", "/p", "hat", None).unwrap();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute(
                "INSERT INTO purged_hats(owner_id,hat_id,purged_at) VALUES (?1,'hat',1)",
                [store.owner_id()],
            )
            .unwrap();
        let state = AppState::new(
            store,
            hennery_kernel::hosts::Hosts::open(&db).unwrap(),
            hennery_kernel::operator::Operator::open(&db).unwrap(),
        );
        let response = page(
            State(state),
            Path("s".into()),
            Query(PageParams {
                entries: None,
                before: None,
                from: None,
                before_turn: None,
                limit: None,
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test(start_paused = true)]
    async fn review_scope_freeze_removes_cached_list_and_items_live_and_resumed() {
        let (_dir, store, conn) = store();
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id":"t1","content":[]}),
        );
        conn.execute(
            "UPDATE sessions SET activity='blocked' WHERE owner_id=?1 AND id='s'",
            [store.owner_id()],
        )
        .unwrap();
        let cursor = store.max_event_id().unwrap();
        let anchor = anchor_now(cursor);
        let (bell, doorbell) = broadcast::channel(10);
        let (tx, mut list_rx) = Outbox::new(QUEUE_BYTES);
        let (follow, follow_anchor) = (store.clone(), anchor.clone());
        let list = tokio::spawn(async move { list_follow(&follow, Some(&follow_anchor), None, doorbell, &tx).await });
        assert!(item(&mut list_rx).await.contains(r#"\"count\":1"#));
        let (tx, mut item_rx) = Outbox::new(QUEUE_BYTES);
        let mut stream = ItemStream::new(store.clone(), "s".into());
        let (item_anchor, item_bell) = (item_anchor_now(&store, cursor), bell.subscribe());
        let items = tokio::spawn(async move { stream.run(Some(&item_anchor), item_bell, &tx).await });
        tokio::task::yield_now().await;
        // Freeze only. No session event, hub ring or deletion follows.
        conn.execute(
            "INSERT INTO purged_hats(owner_id,hat_id,purged_at)
            SELECT ?1,hat_id,1 FROM sessions WHERE owner_id=?1 AND id='s'",
            [store.owner_id()],
        )
        .unwrap();
        assert_eq!(store.max_event_id().unwrap(), cursor);
        let a = item(&mut list_rx).await;
        let b = item(&mut list_rx).await;
        assert!(a.contains("session_removed") && b.contains(r#"\"count\":0"#), "{a} {b}");
        assert!(item(&mut item_rx).await.contains("session_removed"));
        items.await.unwrap().unwrap();
        // A new connection with the SAME event cursor must replay the scope removal.
        let (tx, mut resumed_rx) = Outbox::new(QUEUE_BYTES);
        let (follow, follow_anchor) = (store.clone(), anchor.clone());
        let resumed_bell = bell.subscribe();
        let resumed =
            tokio::spawn(async move { list_follow(&follow, Some(&follow_anchor), None, resumed_bell, &tx).await });
        assert!(item(&mut resumed_rx).await.contains("session_removed"));
        assert!(item(&mut resumed_rx).await.contains(r#"\"count\":0"#));
        let (tx, mut resumed_item_rx) = Outbox::new(QUEUE_BYTES);
        let mut stream = ItemStream::new(store.clone(), "s".into());
        tokio::time::timeout(
            Duration::from_secs(20),
            stream.run(Some(&anchor), bell.subscribe(), &tx),
        )
        .await
        .expect("a frozen resumed stream ends")
        .unwrap();
        assert!(item(&mut resumed_item_rx).await.contains("session_removed"));
        assert_eq!(
            store.max_event_id().unwrap(),
            cursor,
            "scope changes never append frozen-session events"
        );
        drop(list_rx);
        drop(resumed_rx);
        list.await.unwrap().unwrap();
        resumed.await.unwrap().unwrap();
    }

    async fn item(rx: &mut mpsc::Receiver<Queued>) -> String {
        let (event, _room) = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .expect("an item in time")
            .expect("the stream goes on");
        format!("{event:?}")
    }

    fn texts(messages: &[Out]) -> Vec<String> {
        messages.iter().map(|m| format!("{:?}", m.event)).collect()
    }

    /// The session's item anchor at `cursor`: this process's epoch and
    /// the index's generation, as a page would give it.
    fn item_anchor_now(store: &Store, cursor: i64) -> String {
        anchor(&item_epoch(store.index_generation("s").unwrap()), cursor)
    }

    /// The answerable pair: `answerable` is the overlay's alone. A
    /// question with a record is served answerable while it is open with
    /// no answer queued, and not once it is not open; one with no record (none exists for a question
    /// the fold holds, short of a delete racing the read) is served as
    /// folded: not answerable, at its own version.
    #[test]
    fn answerable_comes_from_the_record_and_never_without_one() {
        let (_dir, store, conn) = store();
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        let opened = |pending_id: &str| {
            serde_json::json!({"kind": "pending_opened", "pending_id": pending_id,
                "indexed": {"turn_id": "t1", "pending": {"id": pending_id, "kind": "permission", "option_ids": ["allow"]}},
                "payload": {"toolCall": {"toolCallId": "c1", "title": "Write"},
                            "options": [{"optionId": "allow", "name": "Yes", "kind": "allow_once"}]}})
        };
        let recorded = write(&conn, &store, "pending_opened", opened("p1"));
        conn.execute(
            "INSERT INTO pending(pending_id, session_id, kind, turn_id, option_ids, payload, state, opened_at, owner_id)
             VALUES ('p1', 's', 'permission', 't1', '[\"allow\"]', '{}', 'open', '2026-10-01T00:00:00.000Z', ?1)",
            [store.owner_id()],
        )
        .unwrap();
        let unrecorded = write(&conn, &store, "pending_opened", opened("p2"));
        // Cancelled by the collector, with no verdict event the fold reads
        // as one: the record is not open, so it is not answerable.
        write(&conn, &store, "pending_opened", opened("p3"));
        conn.execute(
            "INSERT INTO pending(pending_id, session_id, kind, turn_id, option_ids, payload, state, opened_at, owner_id)
             VALUES ('p3', 's', 'permission', 't1', '[\"allow\"]', '{}', 'cancelled', '2026-10-01T00:00:00.000Z', ?1)",
            [store.owner_id()],
        )
        .unwrap();
        let page: ItemPage =
            serde_json::from_str(&read_page(&store, "s", None, 20, usize::MAX).unwrap().unwrap()).unwrap();
        let served = |id: &str| -> (bool, i64) {
            let item = page.items.iter().find(|i| i.id == id).unwrap();
            let Body::Question(q) = &item.body else {
                panic!("{item:?}")
            };
            (q.answerable, item.version)
        };
        assert_eq!(served("question:p1"), (true, recorded.event_id));
        assert_eq!(served("question:p2"), (false, unrecorded.event_id));
        assert!(!served("question:p3").0);
    }

    /// The security review's B-1: a resume counts what it writes against
    /// its budget; within it, it sends what it always did, past it, it
    /// resyncs.
    #[test]
    fn a_resume_past_its_budget_resyncs() {
        let (_dir, store, conn) = store();
        let start = write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        write(&conn, &store, "acp_update", tool("c0"));
        // A batch of events that make no item: the later groups lie in
        // the next batch read.
        for _ in 0..BATCH {
            write(&conn, &store, "git_state", serde_json::json!({}));
        }
        for (n, turn) in ["t2", "t3"].iter().enumerate() {
            write(
                &conn,
                &store,
                "user_turn",
                serde_json::json!({"turn_id": turn, "content": []}),
            );
            write(&conn, &store, "acp_update", tool(&format!("c{}", n + 1)));
        }
        let anchor = item_anchor_now(&store, start.event_id);
        let resume = |budget| {
            ItemStream::new(store.clone(), "s".into())
                .resume(Some(&anchor), budget)
                .unwrap()
        };
        let whole = resume(usize::MAX).unwrap();
        let ids: Vec<String> = texts(&whole);
        assert_eq!(ids.len(), 5, "{ids:?}");
        for (text, id) in ids
            .iter()
            .zip(["t1:tool:c0", "t2:0", "t2:tool:c1", "t3:0", "t3:tool:c2"])
        {
            assert!(text.contains(id), "{text} is not {id}");
        }
        let bytes: usize = whole.iter().map(|m| m.bytes).sum();
        assert_eq!(texts(&resume(bytes).unwrap()), ids);
        assert!(resume(bytes - 1).is_none());

        // Past it after a batch, it reads no further: what it holds is
        // bounded as it goes, not only judged at the end.
        let first: usize = whole[0].bytes;
        let reads = |budget| {
            let before = store.view_reads();
            assert!(resume(budget).is_none());
            store.view_reads() - before
        };
        // Past it in the first batch, against past it only in the last.
        let (early, late) = (reads(first - 1), reads(bytes - 1));
        assert!(early < late, "{early} reads, then {late}");
    }

    /// A resume over a long turn holds no more than the fold's window and
    /// one batch: what the window lets go is taken after every batch, and
    /// what stood changed at or before the anchor is dropped at once, so
    /// the turn is never held whole however long it is. The items changed
    /// past the anchor are sent, each once.
    #[test]
    fn a_resume_over_a_long_turn_holds_a_window_and_a_batch_at_most() {
        let (_dir, store, conn) = store();
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        let made = hennery_view::cap::WINDOW_MAX_ITEMS * 10;
        let mut last = 0;
        for n in 0..made {
            last = write(&conn, &store, "acp_update", tool(&format!("c{n}"))).event_id;
        }
        let anchor = item_anchor_now(&store, last - 10);
        let mut stream = ItemStream::new(store.clone(), "s".into());
        let burst = stream.resume(Some(&anchor), usize::MAX).unwrap().unwrap();
        let ids = texts(&burst);
        assert_eq!(ids.len(), 10, "{ids:?}");
        for (text, n) in ids.iter().zip(made - 10..made) {
            assert!(text.contains(&format!("t1:tool:c{n}")), "{text}");
        }
        assert!(
            stream.peak_held <= hennery_view::cap::WINDOW_MAX_ITEMS + BATCH as usize,
            "{} items held at once",
            stream.peak_held
        );
    }

    /// An item the window let go, changed while the index is ahead of the
    /// stream: the stream reads it as the index has it and skips its
    /// events up to there, never folding the turn again from its events
    /// under the store's lock. A turn of twenty thousand entries: the read
    /// is bounded in time, and the item goes out at the index's version.
    #[test]
    fn a_stream_behind_the_index_reads_an_item_as_the_index_has_it() {
        let (_dir, store, conn) = store();
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        for n in 0..20_000 {
            write(&conn, &store, "acp_update", tool(&format!("c{n}")));
        }
        let mut stream = ItemStream::new(store.clone(), "s".into());
        for event in store.events_between("s", 0, i64::MAX, u32::MAX).unwrap() {
            stream.apply(&event).unwrap();
            if event.event_id % 500 == 0 {
                stream.fold.take();
            }
        }
        stream.fold.take();
        assert!(store.catch_up("s").unwrap().done);
        // The first call, done: stored and indexed before the stream reads it.
        let done = write(
            &conn,
            &store,
            "acp_update",
            serde_json::json!({"kind": "acp_update", "indexed": {}, "payload": {"sessionId": "a",
                "update": {"sessionUpdate": "tool_call_update", "toolCallId": "c0", "status": "completed"}}}),
        );
        assert!(store.catch_up("s").unwrap().done);
        let started = std::time::Instant::now();
        stream.apply(&done).unwrap();
        let took = started.elapsed();
        assert!(!stream.overflow);
        let sent = stream.fold.take();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!((sent[0].id.as_str(), sent[0].version), ("t1:tool:c0", done.event_id));
        let hennery_view::Body::ToolCall(call) = &sent[0].body else {
            panic!("{:?}", sent[0]);
        };
        assert_eq!(call.status.as_deref(), Some("completed"));
        assert!(took < Duration::from_millis(100), "the read took {took:?}");
    }

    /// The security review's B-7: a stream's queue holds `cap` bytes; a
    /// message waits for its room, so a slow reader holds the producer
    /// back; one heavier than the queue goes alone, once it is empty.
    #[tokio::test]
    async fn the_queue_holds_its_producer_back_by_bytes() {
        use futures::FutureExt;
        let (tx, mut rx) = Outbox::new(10);
        let message = |bytes: usize| Out::new("x", "y".repeat(bytes - 1));
        assert_eq!(tx.send(message(8)).now_or_never(), Some(true));
        // No room for 8 more: the producer waits.
        let mut waiting = Box::pin(tx.send(message(8)));
        assert_eq!((&mut waiting).now_or_never(), None);
        let taken = rx.recv().await.unwrap();
        drop(taken);
        assert!(waiting.await);
        drop(rx.recv().await.unwrap());
        // Heavier than the queue: alone, and nothing joins it.
        assert_eq!(tx.send(message(100)).now_or_never(), Some(true));
        let mut small = Box::pin(tx.send(message(1)));
        assert_eq!((&mut small).now_or_never(), None);
        drop(rx.recv().await.unwrap());
        assert!(small.await);
    }

    /// The response gives a message's room back as it takes it.
    #[tokio::test]
    async fn the_response_gives_the_queue_its_room_back() {
        use futures::FutureExt;
        let (tx, rx) = Outbox::new(10);
        let mut response = Box::pin(delivered(rx));
        for _ in 0..3 {
            assert_eq!(tx.send(Out::new("x", "y".repeat(7))).now_or_never(), Some(true));
            assert!(response.next().await.is_some());
        }
    }

    /// The review's A-2: a doorbell that lagged is no loss: the stream
    /// reads the store now, and sends what the skipped rings were for.
    #[tokio::test]
    async fn a_lagged_doorbell_reads_now() {
        let (_dir, store, conn) = store();
        let start = write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        let (bell, doorbell) = broadcast::channel(1);
        let (tx, mut rx) = Outbox::new(QUEUE_BYTES);
        let mut items = ItemStream::new(store.clone(), "s".into());
        let anchor = item_anchor_now(&store, start.event_id);
        tokio::spawn(async move { items.run(Some(&anchor), doorbell, &tx).await });
        // Live first: a ring for the session is followed.
        bell.send(write(&conn, &store, "acp_update", tool("c0"))).unwrap();
        assert!(item(&mut rx).await.contains("t1:tool:c0"));
        // Then a ring the stream misses: two rings of another session's
        // overrun the one-message doorbell before the stream runs again.
        write(&conn, &store, "acp_update", tool("c1"));
        let elsewhere = EventDto {
            session_id: "other".into(),
            ..start.clone()
        };
        bell.send(elsewhere.clone()).unwrap();
        bell.send(elsewhere).unwrap();
        assert!(item(&mut rx).await.contains("t1:tool:c1"));
    }

    /// A delete bypasses the list hold both as the first ring and while
    /// an ordinary update is held. Poll the real follower with time
    /// paused: database work and a descheduled test cannot spend its
    /// coalescing budget, and neither path can hide an unwanted timer.
    #[tokio::test(start_paused = true)]
    async fn a_list_removal_bypasses_the_hold_and_leaves_no_upsert() {
        for during_hold in [false, true] {
            let (_dir, store, conn) = store();
            let start = write(
                &conn,
                &store,
                "user_turn",
                serde_json::json!({"turn_id": "t1", "content": []}),
            );
            let anchor = anchor_now(start.event_id);
            let (bell, doorbell) = broadcast::channel(16);
            let (tx, mut rx) = Outbox::new(QUEUE_BYTES);
            let follow = list_follow(&store, Some(&anchor), None, doorbell, &tx);
            tokio::pin!(follow);
            assert!(futures::poll!(&mut follow).is_pending());
            assert!(format!("{:?}", rx.try_recv().unwrap().0).contains("waiting_changed"));

            // Populate the follower's sent-summary cache first. Ordinary
            // updates must actually wait for the full hold.
            bell.send(write(&conn, &store, "acp_update", tool("c0"))).unwrap();
            assert!(futures::poll!(&mut follow).is_pending());
            assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            tokio::time::advance(LIST_COALESCE).await;
            assert!(futures::poll!(&mut follow).is_pending());
            assert!(format!("{:?}", rx.try_recv().unwrap().0).contains("session_upsert"));

            if during_hold {
                conn.execute(
                    "UPDATE sessions SET last_event_at = '2026-10-01T00:00:01.000Z' WHERE id = 's'",
                    [],
                )
                .unwrap();
                bell.send(write(&conn, &store, "acp_update", tool("c1"))).unwrap();
                // Poll until the real follower is inside hold(), without
                // advancing its clock or relying on a spawned task's order.
                assert!(futures::poll!(&mut follow).is_pending());
                assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            }
            conn.execute("UPDATE sessions SET lifecycle = 'closed' WHERE id = 's'", [])
                .unwrap();
            let crate::store::Deletion::Done { event: deleted, .. } = store.delete_session("s", None).unwrap() else {
                panic!("not deleted");
            };
            let rung = Instant::now();
            bell.send(deleted.clone()).unwrap();
            assert!(futures::poll!(&mut follow).is_pending());
            let removed = format!("{:?}", rx.try_recv().expect("delete must not wait for a timer").0);
            assert!(
                removed.contains("session_removed") && removed.contains(r#"\"session_id\":\"s\""#),
                "{removed}"
            );
            assert_eq!(Instant::now(), rung);
            assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

            // A late ordinary ring cannot resurrect the deleted session,
            // even after the cancelled hold would have expired.
            bell.send(EventDto {
                kind: "acp_update".into(),
                ..deleted
            })
            .unwrap();
            assert!(futures::poll!(&mut follow).is_pending());
            tokio::time::advance(LIST_COALESCE * 2).await;
            assert!(futures::poll!(&mut follow).is_pending());
            assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        }
    }

    /// The re-confirmation's ask, the review's A-2 and the plan review's
    /// 3b, for the list stream: a lagged doorbell is read now, not after
    /// the hold, whether the lag is the first ring or comes during a hold,
    /// and loses nothing. Each case has a stream of its own: after a lag
    /// the doorbell still holds its last ring, which would start a hold.
    /// Time is paused: a read now takes no time at all, a hold its whole
    /// `LIST_COALESCE`, however loaded the machine (a wall-clock bound once
    /// failed under load).
    #[tokio::test(start_paused = true)]
    async fn a_lagged_list_doorbell_reads_now() {
        let (_dir, store, conn) = store();
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        // A stream from the owner's last event: its resume sends the
        // count alone.
        let follow = || {
            let (bell, doorbell) = broadcast::channel(1);
            let (tx, rx) = Outbox::new(QUEUE_BYTES);
            let (store, anchor) = (store.clone(), anchor_now(store.max_event_id().unwrap()));
            tokio::spawn(async move { list_follow(&store, Some(&anchor), None, doorbell, &tx).await });
            (bell, rx)
        };
        // `s` changed: each read sends its upsert.
        let change = |at: &str| {
            conn.execute("UPDATE sessions SET last_event_at = ?1 WHERE id = 's'", [at])
                .unwrap();
            write(&conn, &store, "acp_update", tool(at))
        };
        let quick = LIST_COALESCE / 2;

        // The first ring is a lag: two rings overrun the one-message
        // doorbell before the stream runs again.
        let (bell, mut rx) = follow();
        assert!(item(&mut rx).await.contains("waiting_changed"));
        let event = change("2026-10-01T00:00:01.000Z");
        let rung = Instant::now();
        bell.send(event.clone()).unwrap();
        bell.send(event).unwrap();
        let message = item(&mut rx).await;
        assert!(
            message.contains("session_upsert") && message.contains("00:00:01"),
            "{message}"
        );
        assert!(rung.elapsed() < quick, "sent after {:?}", rung.elapsed());

        // A lag during a hold: one ring starts the hold (the stream runs up
        // to it when this task yields: the test's runtime has one thread),
        // then two overrun the doorbell.
        let (bell, mut rx) = follow();
        assert!(item(&mut rx).await.contains("waiting_changed"));
        bell.send(change("2026-10-01T00:00:02.000Z")).unwrap();
        tokio::task::yield_now().await;
        let rung = Instant::now();
        let event = change("2026-10-01T00:00:03.000Z");
        bell.send(event.clone()).unwrap();
        bell.send(event).unwrap();
        let message = item(&mut rx).await;
        assert!(
            message.contains("session_upsert") && message.contains("00:00:03"),
            "{message}"
        );
        assert!(rung.elapsed() < quick, "sent after {:?}", rung.elapsed());
    }

    /// A subagent's updates (Grok, ACP v1: the child's session id, no
    /// `messageId`) fold the same whether the live stream reads them or the
    /// index builds the page from storage: the same ids, the same text,
    /// the same `subagent`. The root's reply stays whole around the
    /// child's text.
    #[test]
    fn the_stream_and_the_index_label_a_childs_items_the_same() {
        let (_dir, store, conn) = store();
        write(
            &conn,
            &store,
            "session_started",
            serde_json::json!({"kind": "session_started", "request_id": "r", "agent_session_id": "a"}),
        );
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": [{"type": "text", "text": "go"}]}),
        );
        let chunk = |session: &str, text: &str| {
            serde_json::json!({"kind": "acp_update", "indexed": {}, "payload": {"sessionId": session,
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}}})
        };
        let mut child_tool = tool("c1");
        child_tool["payload"]["sessionId"] = serde_json::json!("sub");
        for body in [
            chunk("a", "root "),
            chunk("sub", "child "),
            chunk("a", "goes on"),
            child_tool,
            tool("c1"),
            chunk("sub", "child again"),
        ] {
            write(&conn, &store, "acp_update", body);
        }
        let mut stream = ItemStream::new(store.clone(), "s".into());
        for event in store.events_between("s", 0, i64::MAX, u32::MAX).unwrap() {
            stream.apply(&event).unwrap();
        }
        let live: Vec<Item> = stream.fold.take();
        assert!(store.catch_up("s").unwrap().done);
        let mut indexed = store.entries_before("s", None, u32::MAX).unwrap();
        indexed.reverse();
        let shape = |item: &Item| {
            (
                item.id.clone(),
                item.subagent.clone(),
                match &item.body {
                    hennery_view::Body::Message(t) => t.text.clone(),
                    hennery_view::Body::ToolCall(c) => format!("tool {}", c.tool_call_id),
                    hennery_view::Body::UserTurn { .. } => "prompt".into(),
                    other => format!("{other:?}"),
                },
            )
        };
        let live: Vec<_> = live.iter().map(shape).collect();
        let indexed: Vec<_> = indexed.iter().map(|e| shape(&e.item)).collect();
        assert_eq!(live, indexed);
        let texts: Vec<_> = live
            .iter()
            .map(|(_, sub, text)| (sub.as_deref(), text.as_str()))
            .collect();
        assert_eq!(
            texts,
            [
                (None, "prompt"),
                (None, "root goes on"),
                (Some("sub"), "child "),
                (Some("sub"), "tool c1"),
                (None, "tool c1"),
                (Some("sub"), "child again"),
            ]
        );
        assert_ne!(live[3].0, live[4].0, "the child's call is not the root's");
        // A second batch after a resume under a new id: the stream goes on
        // from where it stood, the index from its state, both with the
        // root set changed between the batches.
        write(
            &conn,
            &store,
            "session_started",
            serde_json::json!({"kind": "session_started", "request_id": "r2", "agent_session_id": "b"}),
        );
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t2", "content": [{"type": "text", "text": "more"}]}),
        );
        for body in [
            chunk("b", "new root "),
            chunk("sub", "child still"),
            chunk("b", "speaks"),
        ] {
            write(&conn, &store, "acp_update", body);
        }
        for event in store.events_between("s", stream.cursor, i64::MAX, u32::MAX).unwrap() {
            stream.apply(&event).unwrap();
        }
        let live: Vec<_> = stream.fold.take().iter().map(shape).collect();
        assert!(store.catch_up("s").unwrap().done);
        let mut indexed = store.entries_before("s", None, u32::MAX).unwrap();
        indexed.reverse();
        let indexed: Vec<_> = indexed
            .iter()
            .filter(|e| e.item.turn_id.as_deref() == Some("t2"))
            .map(|e| shape(&e.item))
            .collect();
        assert_eq!(live, indexed);
        let texts: Vec<_> = live
            .iter()
            .map(|(_, sub, text)| (sub.as_deref(), text.as_str()))
            .collect();
        assert_eq!(
            texts,
            [
                (None, "prompt"),
                (None, "new root speaks"),
                (Some("sub"), "child still")
            ]
        );
    }

    /// The review's round 2, P1: a stream resumed with an anchor from
    /// before the session's index was built again (a root learnt late) is
    /// told `resync_required`, since the entries the client holds may
    /// read differently now; the page it reads then gives an anchor the
    /// next connection resumes from, and that one streams on.
    #[tokio::test(start_paused = true)]
    async fn a_stream_resumed_from_before_a_rebuild_resyncs_and_the_next_connection_goes_on() {
        let (_dir, store, conn) = store();
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": [{"type": "text", "text": "go"}]}),
        );
        let chunk = |session: &str, text: &str| {
            serde_json::json!({"kind": "acp_update", "indexed": {}, "payload": {"sessionId": session,
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}}})
        };
        write(&conn, &store, "acp_update", chunk("sub", "was the root's"));
        let anchor_of = |page: &str| {
            let page: ItemPage = serde_json::from_str(page).unwrap();
            anchor(&page.epoch, page.revision)
        };
        let page = read_page(&store, "s", None, 20, usize::MAX).unwrap().unwrap();
        let old = anchor_of(&page);
        assert!(
            ItemStream::new(store.clone(), "s".into())
                .resume(Some(&old), usize::MAX)
                .unwrap()
                .is_some(),
            "the page's anchor resumes while the index stands"
        );
        // The root learnt late: the index is built again.
        store.reset_index("s").unwrap();
        assert!(
            ItemStream::new(store.clone(), "s".into())
                .resume(Some(&old), usize::MAX)
                .unwrap()
                .is_none(),
            "an anchor from before the rebuild is resync_required"
        );
        // The client reads a page and connects with its anchor: no loop.
        let page = read_page(&store, "s", None, 20, usize::MAX).unwrap().unwrap();
        let fresh = anchor_of(&page);
        let (bell, doorbell) = broadcast::channel(10);
        let (tx, mut rx) = Outbox::new(QUEUE_BYTES);
        let mut stream = ItemStream::new(store.clone(), "s".into());
        let run_anchor = fresh.clone();
        let task = tokio::spawn(async move { stream.run(Some(&run_anchor), doorbell, &tx).await });
        tokio::task::yield_now().await;
        let event = write(&conn, &store, "acp_update", chunk("sub", " and goes on"));
        bell.send(event).unwrap();
        let sent = item(&mut rx).await;
        assert!(
            sent.contains("and goes on") && !sent.contains("resync_required"),
            "{sent}"
        );
        // And the stream's own anchor resumes too.
        let resumed = ItemStream::new(store.clone(), "s".into())
            .resume(Some(&fresh), usize::MAX)
            .unwrap();
        assert!(resumed.is_some(), "the fresh anchor resumes");
        drop(rx);
        task.await.unwrap().unwrap();
    }

    /// A session indexed up to its last event, and the stream's anchor
    /// at its first, with a second connection holding the write lock.
    fn indexed_under_a_held_write_lock() -> (tempfile::TempDir, Arc<Store>, rusqlite::Connection, String) {
        let (dir, store, conn) = store();
        let start = write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        write(&conn, &store, "acp_update", tool("c0"));
        assert!(store.catch_up("s").unwrap().done);
        let anchor = item_anchor_now(&store, start.event_id);
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        (dir, store, conn, anchor)
    }

    /// Reading a session whose index stands takes no write lock: with one
    /// held for the whole read by another connection (a waiting read would
    /// end in `database is locked`), a page by turns is served.
    #[test]
    fn a_page_by_turns_is_read_while_another_connection_writes() {
        let (_dir, store, _writer, _) = indexed_under_a_held_write_lock();
        let page = read_page(&store, "s", None, 20, usize::MAX).unwrap().unwrap();
        assert!(page.contains("t1:tool:c0"), "{page}");
    }

    /// As above, for a page by entries: with nothing to fold, catching the
    /// index up writes nothing and takes no lock.
    #[test]
    fn a_page_by_entries_is_read_while_another_connection_writes() {
        let (_dir, store, _writer, _) = indexed_under_a_held_write_lock();
        match read_entry_page(&store, "s", EntryAt::Last, 10, usize::MAX, Duration::from_secs(1)) {
            EntryRead::Page(page) => assert!(page.contains("t1:tool:c0"), "{page}"),
            other => panic!("{other:?}"),
        }
    }

    /// As above, for a stream that resumes.
    #[test]
    fn a_stream_resumes_while_another_connection_writes() {
        let (_dir, store, _writer, anchor) = indexed_under_a_held_write_lock();
        let sent = ItemStream::new(store.clone(), "s".into())
            .resume(Some(&anchor), usize::MAX)
            .unwrap()
            .expect("the anchor resumes");
        assert!(texts(&sent).iter().any(|m| m.contains("t1:tool:c0")));
    }

    /// A session with no root known yet and a tool call under the id
    /// `sub`, read as the root's; and a second store on its database.
    fn before_its_root_is_known() -> (tempfile::TempDir, Arc<Store>, rusqlite::Connection, Store) {
        let (dir, store, conn) = store();
        write(
            &conn,
            &store,
            "user_turn",
            serde_json::json!({"turn_id": "t1", "content": []}),
        );
        let mut call = tool("c0");
        call["payload"]["sessionId"] = serde_json::json!("sub");
        write(&conn, &store, "acp_update", call);
        let other = Store::open(&dir.path().join("hennery.db")).unwrap();
        (dir, store, conn, other)
    }

    /// The root learnt late, as the collector applies it: the start, and
    /// the index begun again, in one transaction of another connection.
    fn learn_the_root(conn: &rusqlite::Connection, store: &Store) {
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        write(
            conn,
            store,
            "session_started",
            serde_json::json!({"kind": "session_started", "request_id": "r", "agent_session_id": "root"}),
        );
        crate::history::reset_index_in(conn, store.owner_id(), "s").unwrap();
        conn.execute_batch("COMMIT").unwrap();
    }

    /// The review of #542's follow-up: the index begun again while a
    /// stream resumes, whether before it read the history or after, is
    /// `resync_required`. The anchor goes no further under the old
    /// generation, which would lose what changed of earlier entries.
    #[test]
    fn a_reset_while_a_stream_resumes_resyncs_it() {
        for at in [Resume::Begun, Resume::Read] {
            let (_dir, store, conn, _other) = before_its_root_is_known();
            let anchor = item_anchor_now(&store, store.revision("s").unwrap());
            let mut stream = ItemStream::new(store.clone(), "s".into());
            let sent = stream
                .resume_between(Some(&anchor), usize::MAX, |now| {
                    if now == at {
                        learn_the_root(&conn, &store);
                    }
                })
                .unwrap();
            assert!(
                sent.is_none(),
                "reset at {at:?}, but resumed at {} with {:?}",
                stream.anchor_now(),
                texts(&sent.unwrap())
            );
        }
    }

    /// A page's items and its epoch are of one generation: the index begun
    /// again after the items were read has them read again, so no two
    /// pages of one epoch read the same entries differently.
    #[test]
    fn a_page_overtaken_by_a_reset_is_read_again() {
        let (_dir, store, conn, _other) = before_its_root_is_known();
        let mut reads = 0;
        let page = read_page_between(&store, "s", None, 20, usize::MAX, || {
            reads += 1;
            if reads == 1 {
                learn_the_root(&conn, &store);
            }
        })
        .unwrap()
        .unwrap();
        let after = read_page(&store, "s", None, 20, usize::MAX).unwrap().unwrap();
        assert_eq!(page, after);
        let page: ItemPage = serde_json::from_str(&page).unwrap();
        assert_eq!(page.epoch, item_epoch(2));
        let call = page
            .items
            .iter()
            .find(|item| matches!(item.body, Body::ToolCall(_)))
            .unwrap();
        assert_eq!(call.subagent.as_deref(), Some("sub"));
        assert_eq!(reads, 2);
    }

    /// A page overtaken again and again is served in the end, under the
    /// generation from before its items were read: a stream that connects
    /// with it resyncs, and nothing resumes on mixed entries.
    #[test]
    fn a_page_overtaken_every_time_is_served_as_stale() {
        let (_dir, store, _conn, other) = before_its_root_is_known();
        let mut reads = 0;
        let page = read_page_between(&store, "s", None, 20, usize::MAX, || {
            reads += 1;
            other.reset_index("s").unwrap();
        })
        .unwrap()
        .unwrap();
        assert_eq!(reads, 3);
        let page: ItemPage = serde_json::from_str(&page).unwrap();
        assert_eq!(
            page.epoch,
            item_epoch(3),
            "the last read's own generation, reset since to 4"
        );
        let resumed = ItemStream::new(store.clone(), "s".into())
            .resume(Some(&anchor(&page.epoch, page.revision)), usize::MAX)
            .unwrap();
        assert!(resumed.is_none(), "its anchor resyncs");
    }
}
