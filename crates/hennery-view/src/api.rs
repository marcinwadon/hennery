//! The view API's wire types (client view spec §4): what the collector's
//! view routes answer and stream, around the items.
//!
//! Both streams name a position as `<epoch>:<revision>`, the epoch being
//! `<FOLD_VERSION>.<boot>`: `boot` is made once per collector process, so a
//! restart, a restored backup or a new fold each force one resync (plan
//! 4a-ii; the review's A-1). Making `boot` is the collector's: these types
//! read no clock and no random source.
//!
//! The item stream's SSE events: `item` (an `Item`), `item_removed`
//! (`ItemRemoved`, reserved), `catalog_changed` (the protocol's
//! `SessionCatalog`, whole, after a burst's items, when one of its events
//! changed the catalogue), `session_removed` (`SessionRemoved`, last) and
//! `resync_required` (`{}`). The list stream's: `session_upsert` (a
//! `SessionSummary`), `session_removed`, `waiting_changed`
//! (`WaitingChanged`: after every resume, and whenever the count changes,
//! a burst's last message) and `resync_required`.
//!
//! Any message that ends a burst carries the id `<epoch>:<cursor>`; no
//! other carries one, and every id a stream sends resumes it.

use crate::FOLD_VERSION;
use crate::item::Item;
use hennery_proto::rest::{SessionItem, StoredBlock};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// `GET /api/view/sessions/{id}`: whole groups of a session's items,
/// oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ItemPage {
    /// Pagination boundary independent of cross-turn entity placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub before_turn: Option<String>,
    pub items: Vec<Item>,
    /// The session's greatest event id when the page was read: no item
    /// here is from a later event. The item stream resumes after it.
    #[ts(type = "number")]
    pub revision: i64,
    /// The collector's epoch: `?after=<epoch>:<revision>` on the item stream.
    pub epoch: String,
    /// Groups exist before the page's first: `before_turn=<its turn_id>`
    /// gets them.
    pub older: bool,
}

/// `GET /api/view/sessions/{id}?entries=N[&before=<cursor>]`: a page of a
/// session's transcript by entries (the redesign's dynamic history): the
/// last `N` items the session's events ever made, in the order each first
/// appeared, as each last stood, or the `N` before `before`'s. Whole
/// turns are not the unit: a turn of any length pages like any other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct EntryPage {
    /// Oldest first, each with its `entry`.
    pub items: Vec<Item>,
    /// The session's open questions that are not among `items`, so the
    /// operator sees what is asked wherever the page is; at most
    /// `cap::GROUP_MAX_QUESTIONS`.
    pub pinned: Vec<Item>,
    /// The turn the page's first item is in, for the strip above the
    /// transcript: even when that turn's own prompt is not among `items`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub turn: Option<PageTurn>,
    /// The session's greatest event id folded into the page: no item here
    /// is from a later event. The item stream resumes after it.
    #[ts(type = "number")]
    pub revision: i64,
    /// The collector's epoch: `?after=<epoch>:<revision>` on the item stream.
    pub epoch: String,
    /// Entries exist before the page's first: `before` gets them.
    pub older: bool,
    /// The cursor of the page before this one, when `older`. Bound to the
    /// session and its index's generation: after the index renumbers
    /// (a late steering admission, a new fold), the server answers 400
    /// `stale_cursor` and the client reads the last page afresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub before: Option<String>,
    /// How many entries the session has, so far.
    #[ts(type = "number")]
    pub entries: i64,
    /// The index's generation the page and its cursor are of: pages of
    /// one generation number the same items the same.
    #[ts(type = "number")]
    pub generation: i64,
    /// How many entries of one turn the transcript loads by itself, when
    /// the session's hat has a limit (`HatItem.history_limit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number", optional)]
    pub limit: Option<i64>,
}

/// The turn an entry page starts in (`EntryPage::turn`): what the strip
/// above the transcript shows of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct PageTurn {
    /// Its group's key: the turn id, or `start` for the preamble.
    pub group_id: String,
    /// The entry of the prompt that started it; none for the preamble.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number", optional)]
    pub entry: Option<i64>,
    /// The start of the prompt's text, clipped.
    pub text: String,
    /// When the turn started (its first item's time, RFC 3339, UTC).
    pub started_at: String,
    /// When it ended, if it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub ended_at: Option<String>,
    /// How many of the turn's entries come before the page's first.
    #[ts(type = "number")]
    pub entries_before: i64,
    /// How many entries the turn has, so far.
    #[ts(type = "number")]
    pub entries: i64,
}

/// One session in the view's list: the list item, bounded, and whether a
/// question waits for the operator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct SessionSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub work: Option<crate::work::SessionWork>,
    #[serde(flatten)]
    pub session: SessionItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub configuration_error: Option<String>,
    /// An open question: the agent waits on it, in a turn or outside one,
    /// whether or not an answer is queued (a question outside a turn sets
    /// no `blocked` activity).
    pub question_waits: bool,
    #[serde(default)]
    pub operator_attention: u32,
    /// Latest unseen agent activity, independent of operator attention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub unseen: Option<UnseenActivity>,
    /// A completed or failed result the operator has not read. Reading it
    /// never answers a permission or an elicitation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub review: Option<ReviewResult>,
    #[serde(default)]
    pub parent_handled_questions: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub family: Option<FamilySummary>,
    /// When the next turn the session scheduled for itself is due, in Unix
    /// milliseconds. None while the operator holds the session parked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub next_scheduled_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ReviewResult {
    #[ts(type = "number")]
    pub event_id: i64,
    pub turn_id: String,
    pub outcome: hennery_proto::frames::TurnOutcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct UnseenActivity {
    #[ts(type = "number")]
    pub event_id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct FamilyLink {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title_source: Option<hennery_proto::rest::TitleSource>,
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ChildCounts {
    pub total: u32,
    pub active: u32,
    pub waiting: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct FamilySummary {
    #[ts(type = "number")]
    pub revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent: Option<FamilyLink>,
    pub child_counts: ChildCounts,
    /// At most three children; the family route pages the rest.
    pub children: Vec<FamilyLink>,
    pub attention: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct FamilyOperation {
    pub operation_id: String,
    pub tool: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub pending_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct FamilyQuestion {
    pub pending_id: String,
    pub kind: String,
    pub handling: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct FamilyChild {
    pub summary: SessionSummary,
    pub routing: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reason: Option<String>,
    /// Latest 16 receipts, bounded independently of transcript size.
    pub operations: Vec<FamilyOperation>,
    pub questions: Vec<FamilyQuestion>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct FamilyPage {
    pub summary: SessionSummary,
    pub children: Vec<FamilyChild>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
    pub questions: Vec<FamilyQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub routing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reason: Option<String>,
}

/// `GET /api/view/sessions`: a page of summaries, as `GET /api/sessions`
/// pages its items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct SummaryPage {
    pub sessions: Vec<SessionSummary>,
    /// Where the next page starts, for `cursor` (opaque); absent on the
    /// last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
    /// The owner's greatest event id, read before the page: the list
    /// stream resumes after it.
    #[ts(type = "number")]
    pub revision: i64,
    /// The collector's epoch: `?after=<epoch>:<revision>` on the list stream.
    pub epoch: String,
    /// How many of the owner's sessions wait for the operator: `blocked`,
    /// or with an open question (`question_waits`). Within `hat` when one
    /// is given; whatever the cursor, `q` and `lifecycle`.
    pub waiting: u32,
    /// The list's tab counts (redesign 2026-12 §4), within `hat` as
    /// `waiting` is; absent from an older collector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub counts: Option<ListCounts>,
    /// How many sessions wait for the operator in each hat with one, for
    /// the hat switch; absent from an older collector.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<HatWaiting>>", optional)]
    pub hats_waiting: Vec<HatWaiting>,
    // Navigation shortcuts across hats and lifecycles, outside the paged result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<SessionSummary>>", optional)]
    pub sidebar_pins: Vec<SessionSummary>,
}

/// SSE `waiting_changed`'s data, on the list stream: `SummaryPage`'s
/// `waiting`, within the stream's `?hat=`, as of the burst it ends. Sent
/// after every resume, then whenever it changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct WaitingChanged {
    pub count: u32,
    /// `SummaryPage`'s `counts`, as of the same cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub counts: Option<ListCounts>,
    /// `SummaryPage`'s `hats_waiting`, as of the same cursor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<HatWaiting>>", optional)]
    pub hats_waiting: Vec<HatWaiting>,
}

/// The session list's tab counts (redesign 2026-12 §4): sessions, each
/// counted once, as the list's status filter reads a summary. Within the
/// page's hat; every lifecycle but `deleted`; whatever the cursor, `q`
/// and `lifecycle`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ListCounts {
    /// `SummaryPage`'s `waiting`.
    pub waiting: u32,
    /// Active, with a turn running (or its activity unknown).
    pub running: u32,
    /// Active and idle, with background work still active.
    pub background: u32,
    /// Parked, or presumed parked because the host went quiet.
    pub parked: u32,
    pub failed: u32,
}

/// One hat's count of sessions waiting for the operator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct HatWaiting {
    pub hat_id: String,
    pub waiting: u32,
}

/// SSE `item_removed`'s data. Reserved: the fold removes nothing yet, and
/// a client must still handle it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ItemRemoved {
    pub id: String,
}

/// SSE `session_removed`'s data: the session was deleted (plan 9a). On the
/// item stream it is the last message, with no id; on the list stream it
/// carries `<epoch>:<cursor>` only when it ends a burst, as any message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct SessionRemoved {
    pub session_id: String,
}

/// `GET /api/view/sessions/{id}/turns/{turn_id}`: the prompt of a turn
/// that was not delivered (a `turn_not_delivered` marker's `about_turn`),
/// so a client can offer to send it again. A turn that was delivered has
/// its `user_turn` item instead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct TurnContent {
    pub turn_id: String,
    /// The prompt as it was stored, whole (4a-ii's security review, B-4):
    /// sent again, it is the prompt the operator wrote. Images are the
    /// owner's attachments, by `sha256`.
    pub content: Vec<StoredBlock>,
}

/// The epoch of a collector process whose boot token is `boot`.
pub fn epoch(boot: &str) -> String {
    format!("{FOLD_VERSION}.{boot}")
}

/// A stream position, `<epoch>:<revision>`, as its epoch and revision.
/// Split at the last `:`; `None` for anything else, a negative revision
/// included.
pub fn parse_anchor(anchor: &str) -> Option<(&str, i64)> {
    let (epoch, revision) = anchor.rsplit_once(':')?;
    let revision: i64 = revision.parse().ok()?;
    (!epoch.is_empty() && revision >= 0).then_some((epoch, revision))
}

/// The position `<epoch>:<revision>`, as the streams send it.
pub fn anchor(epoch: &str, revision: i64) -> String {
    format!("{epoch}:{revision}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_anchor_round_trips_and_anything_else_is_none() {
        let epoch = epoch("00ff00ff00ff00ff");
        assert_eq!(epoch, format!("{FOLD_VERSION}.00ff00ff00ff00ff"));
        assert_eq!(parse_anchor(&anchor(&epoch, 42)), Some((epoch.as_str(), 42)));
        // Split at the last `:`.
        assert_eq!(parse_anchor("a:b:7"), Some(("a:b", 7)));
        for bad in ["", "7", ":7", "e:", "e:x", "e:-1", "e:1.5", "e: 1"] {
            assert_eq!(parse_anchor(bad), None, "{bad:?}");
        }
    }

    /// A summary is the list item's fields and `question_waits`, on one
    /// level.
    #[test]
    fn a_summary_is_the_list_item_flattened() {
        let session = SessionItem {
            acp_protocol: None,
            acp_fallback: None,
            background: None,
            sidebar_pinned: false,
            session_id: "s".into(),
            host_id: "h".into(),
            agent: "fake".into(),
            cwd: "/tmp".into(),
            project_root: Some("/projects/repository".into()),
            hat_id: String::new(),
            title: None,
            title_source: None,
            lifecycle: "active".into(),
            activity: None,
            failure_reason: None,
            presumed_parked: false,
            git_branch: None,
            git_dirty: None,
            model: None,
            mode: None,
            created_at: "2026-10-02T08:00:00.000Z".into(),
            last_event_at: "2026-10-02T08:00:00.000Z".into(),
        };
        let summary = SessionSummary {
            work: None,
            unseen: None,
            review: None,
            configuration_error: None,
            session: session.clone(),
            question_waits: true,
            operator_attention: 1,
            parent_handled_questions: 0,
            family: None,
            next_scheduled_at: None,
        };
        let mut expected = serde_json::to_value(&session).unwrap();
        expected["question_waits"] = true.into();
        expected["operator_attention"] = 1.into();
        expected["parent_handled_questions"] = 0.into();
        let value = serde_json::to_value(&summary).unwrap();
        assert_eq!(value, expected);
        assert_eq!(serde_json::from_value::<SessionSummary>(value).unwrap(), summary);
    }
}
