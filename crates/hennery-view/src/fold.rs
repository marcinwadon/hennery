//! The display fold (frontend §6.1; client view spec §3): stored events in,
//! items out.
//!
//! A session's events are cut into groups at each `user_turn` event; the
//! events before the first form the preamble. Every merge stays inside its
//! group for ordinal items: a chunk run, the legacy plan, a question's
//! verdict. So folding from any group's start gives the same items, with
//! the same ids and versions, for the groups it covers as folding the whole
//! session: a page folds only its own turns, and the item stream keeps only
//! the current group in memory. Groups are cut on the `kind` column, which
//! only the collector writes as `user_turn`: no host or agent can forge
//! one (the review's O-3). ACP entities with session-scoped IDs may be
//! updated across groups, with the index supplying their prior state.
//!
//! `apply` changes the state; `take` hands out what changed since the last
//! `take`, each item once and whole, so a page or a resume writes each item
//! out once, not once per chunk (the review's A-6).
//!
//! A fold made with `new` holds a whole group and elides it past the
//! group's budget (`cap::GROUP_MAX_ITEMS`, `cap::GROUP_MAX_BYTES`). One
//! made with `windowed` holds only a window of the group's newest items
//! and never elides for size: an item the window let go is read back
//! through its `Hydrate` when an event changes it, so its owner (the
//! transcript index) keeps every item the fold ever handed out. Both make
//! the same items, with the same ids and versions, up to the point where
//! the first elides.

use crate::cap::{
    CHILD_RUNS_MAX, CODE_MAX_BYTES, GROUP_MAX_BYTES, GROUP_MAX_ITEMS, GROUP_MAX_QUESTIONS, ID_MAX_BYTES,
    LABEL_MAX_BYTES, NOTE_MAX_BYTES, PLAN_MAX_ENTRIES, RAW_MAX_BYTES, TEXT_MAX_BYTES, WINDOW_MAX_BYTES,
    WINDOW_MAX_ITEMS, append, clip, cut, json_text,
};
use crate::item::{
    Body, CompactionStatus, Item, Marker, MarkerKind, PlanEntry, Question, Text, ToolCall, Unrecognised,
};
use crate::{native, question, tool};
use hennery_proto::frames::{PendingKind, PendingReason};
use hennery_proto::rest::{EventDto, PendingState, StoredBlock};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// The key of the preamble group in item ids.
pub const PREAMBLE: &str = "start";

/// ACP metadata updates that make no transcript item and do not break a
/// chunk run. Cursor anchors/capabilities describe protocol positions, not
/// conversation content; a `token_usage` counts a model call (ACP v2, the
/// root's and its subagents'), which the host reads from the turn's idle;
/// their raw events remain available in storage.
pub const SILENT_UPDATES: [&str; 10] = [
    "cursor_update",
    "token_usage",
    "state_update",
    "grok_background_tasks",
    "replay_complete",
    "available_commands_update",
    "usage_update",
    "session_info_update",
    "current_mode_update",
    "config_option_update",
];

/// Event kinds that make no item: the session's own state, shown by the
/// session list and the header.
pub const SILENT_EVENTS: [&str; 16] = [
    "session_seen",
    "sidebar_pin_changed",
    "family_changed",
    "queue_changed",
    "steering_attempt",
    "steering_result",
    "steering_history_changed",
    "result_read",
    "session_started",
    "turn_started",
    "config_applied",
    "git_state",
    "project_root",
    "quota_status",
    // Its `operator_closed` is the divider.
    "session_closed",
    // Its `session_parked` is the divider.
    "operator_parked",
];

/// The key of the group a `user_turn` event starts, which its items carry
/// as `turn_id`: its turn id, or `event-<event_id>` when that is missing,
/// empty or past `ID_MAX_BYTES`. The view API places a question built from
/// the store's record by it.
pub fn group_key(event_id: i64, turn_id: Option<&str>) -> String {
    match turn_id.filter(|t| !t.is_empty() && t.len() <= ID_MAX_BYTES) {
        Some(turn) => turn.to_string(),
        None => format!("event-{event_id}"),
    }
}

/// The id of a question's item: pending ids are host-minted and unique
/// (plan 4a-i decision 3).
pub fn question_id(pending_id: &str) -> String {
    format!("question:{pending_id}")
}

/// Who may answer a question now: the server's pending set (F-15).
pub trait Answerable {
    /// Open, with no answer queued.
    fn answerable(&self, pending_id: &str) -> bool;
}

impl<F: Fn(&str) -> bool> Answerable for F {
    fn answerable(&self, pending_id: &str) -> bool {
        self(pending_id)
    }
}

/// Where a windowed fold's owner keeps the items the fold handed out: an
/// item the window let go comes back from here when an event changes it,
/// as it last stood, with a terminal's retained output bytes (empty for
/// any other item).
pub trait Hydrate {
    fn hydrate(&self, id: &str) -> Option<(Item, Vec<u8>)>;
}

impl<F: Fn(&str) -> Option<(Item, Vec<u8>)>> Hydrate for F {
    fn hydrate(&self, id: &str) -> Option<(Item, Vec<u8>)> {
        self(id)
    }
}

/// A whole-group fold's `Hydrate`: it holds its group, and reads nothing
/// back.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHydrate;

impl Hydrate for NoHydrate {
    fn hydrate(&self, _: &str) -> Option<(Item, Vec<u8>)> {
        None
    }
}

/// How many of a group's items a windowed fold holds, and what they may
/// weigh together (`weight`). Past either, the oldest go, but the item a
/// chunk run is merging into and those the event at hand changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub items: usize,
    pub bytes: usize,
}

impl Window {
    /// The window the transcript index folds with.
    pub const DEFAULT: Window = Window {
        items: WINDOW_MAX_ITEMS,
        bytes: WINDOW_MAX_BYTES,
    };
    /// Holds everything: a whole session's items, never elided, for
    /// checking a bounded fold against.
    pub const UNBOUNDED: Window = Window {
        items: usize::MAX,
        bytes: usize::MAX,
    };
}

/// Where a windowed fold stands in its group, without its window: enough
/// to go on from after a restart, every item it handed out kept by its
/// owner. `Fold::state` gives it, `Fold::windowed_from` takes it up.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FoldState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    pub group: String,
    pub ordinal: u64,
    pub questions: usize,
    pub elided: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The chunk run of each subagent being merged into, by the child's
    /// native session id, the one begun longest ago first: at most
    /// `CHILD_RUNS_MAX`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_runs: Vec<(String, String)>,
}

/// Where a fold stands before its first event: in the preamble, as
/// `Fold::empty` is, so an index's first batch names items as a fresh
/// fold does.
impl Default for FoldState {
    fn default() -> Self {
        Self {
            turn: None,
            group: PREAMBLE.to_string(),
            ordinal: 0,
            questions: 0,
            elided: false,
            run: None,
            child_runs: Vec::new(),
        }
    }
}

/// What bounds a fold's group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Limits {
    /// The group's budget: past it, the group is elided.
    Group,
    /// A window of the newest items: past it, the oldest are let go.
    Window(Window),
}

/// Items in the order they first appeared, each as it last stood.
#[derive(Debug, Default)]
pub struct Items {
    items: Vec<Item>,
    at: HashMap<String, usize>,
}

impl Items {
    /// Put in an item: replace it where it is, or add it at the end.
    pub fn upsert(&mut self, item: Item) {
        match self.at.get(&item.id) {
            Some(&at) => self.items[at] = item,
            None => {
                self.at.insert(item.id.clone(), self.items.len());
                self.items.push(item);
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<&Item> {
        self.items.get(*self.at.get(id)?)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Item> {
        self.items.get_mut(*self.at.get(id)?)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn into_vec(self) -> Vec<Item> {
        self.items
    }

    /// Take out the items with these ids, keeping the others' order.
    fn remove_all(&mut self, ids: &HashSet<String>) -> Vec<Item> {
        let (gone, kept): (Vec<Item>, Vec<Item>) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|item| ids.contains(&item.id));
        self.items = kept;
        self.at = self
            .items
            .iter()
            .enumerate()
            .map(|(at, item)| (item.id.clone(), at))
            .collect();
        gone
    }
}

/// What an item weighs held in memory, near enough: its strings' bytes,
/// and a little for the rest. The group's budget sums it.
pub fn weight(item: &Item) -> usize {
    let opt = |s: &Option<String>| s.as_ref().map_or(0, String::len);
    64 + item.id.len()
        + item.ts.len()
        + opt(&item.turn_id)
        + opt(&item.subagent)
        + match &item.body {
            Body::Artifact { artifact } => artifact.title.len() + artifact.name.len() + 512,
            Body::UserTurn { content, .. } => content
                .iter()
                .map(|block| match block {
                    StoredBlock::Text { text } => text.len() + 16,
                    StoredBlock::Image { mime_type, sha256, .. } => mime_type.len() + sha256.len() + 24,
                    StoredBlock::File {
                        name,
                        mime_type,
                        sha256,
                        ..
                    } => name.len() + mime_type.len() + sha256.len() + 32,
                    StoredBlock::PluginContext { startup } => serde_json::to_vec(startup).map_or(8192, |b| b.len()),
                })
                .sum(),
            Body::Message(text) | Body::Thinking(text) => text.text.len(),
            Body::PluginContext { startup } => serde_json::to_vec(startup).map_or(8192, |b| b.len()),
            Body::ToolCall(call) => tool::weight(call),
            Body::SessionMessage(message) => native::message_weight(message),
            Body::Subagent(child) => {
                child.session_id.len()
                    + opt(&child.title)
                    + opt(&child.description)
                    + child
                        .state
                        .as_ref()
                        .map_or(0, |state| state.state.len() + opt(&state.stop_reason) + 8)
            }
            Body::Terminal {
                terminal_id,
                command,
                cwd,
                output,
                signal,
                ..
            } => terminal_id.len() + opt(command) + opt(cwd) + output.len() + opt(signal),
            Body::Plan { entries, plan_key, .. } => {
                opt(plan_key)
                    + entries
                        .iter()
                        .map(|e| e.content.len() + opt(&e.priority) + opt(&e.status) + 16)
                        .sum::<usize>()
            }
            Body::Question(question) => question.pending_id.len() + question::weight(&question.request),
            Body::Marker(marker) => {
                opt(&marker.reason) + opt(&marker.text) + opt(&marker.from) + opt(&marker.to) + opt(&marker.about_turn)
            }
            Body::Compaction { summary, error, .. } => summary.len() + opt(error),
            Body::Unrecognised(u) => u.update_kind.len() + u.raw.len(),
        }
}

/// The fold's state: the current group's items, and what changed since the
/// last `take`.
pub struct Fold<H: Hydrate = NoHydrate> {
    /// The current group's turn id; `None` in the preamble.
    turn: Option<String>,
    /// The current group's key in ids: its turn id, or `start`.
    group: String,
    /// Items made so far in the group that take an ordinal id.
    ordinal: u64,
    /// The current group's items.
    items: Items,
    /// Their weight together, and how many there are, questions apart.
    bytes: usize,
    count: usize,
    questions: usize,
    /// The group went past its budget: it makes and changes nothing more,
    /// but its questions.
    elided: bool,
    /// The root's chunk run being merged into: its item's id.
    run: Option<String>,
    /// Each subagent's chunk run being merged into, by the child's native
    /// session id, the one begun longest ago first: a child's text never
    /// joins the root's, nor another child's. At most `CHILD_RUNS_MAX`:
    /// past it the oldest is forgotten, and that child's next chunk
    /// starts a new message. A run's item may leave the window; it is
    /// read back when the child's next chunk comes (`present`).
    child_runs: Vec<(String, String)>,
    /// Each terminal's output as received, up to `TEXT_MAX_BYTES`: its
    /// item shows them as text.
    terminal_bytes: HashMap<String, Vec<u8>>,
    /// Ids changed since the last `take`, in the order each first changed.
    dirty: Vec<String>,
    dirty_set: HashSet<String>,
    /// What changed in groups that have ended, or left the window, since
    /// the last `take`.
    flushed: Items,
    /// The retained output bytes of terminals that left the window since
    /// the last `take`.
    flushed_bytes: HashMap<String, Vec<u8>>,
    /// Ids the event being applied changed.
    touched: Vec<String>,
    /// Ids the event being applied is about (changed or not): an event
    /// about another item than the run's breaks the run.
    addressed: Vec<String>,
    /// The event being applied (`apply`).
    applying: i64,
    /// Items read back from the owner at a version at or past the event
    /// being applied: the owner (the index) is ahead of this fold. Each
    /// goes on as the owner had it, and its events up to that version
    /// change nothing here, as they are in it already.
    ahead: HashMap<String, i64>,
    limits: Limits,
    /// Where a windowed fold reads back the items it let go.
    hydrator: Option<H>,
}

impl<H: Hydrate> std::fmt::Debug for Fold<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fold")
            .field("turn", &self.turn)
            .field("group", &self.group)
            .field("ordinal", &self.ordinal)
            .field("items", &self.items)
            .field("bytes", &self.bytes)
            .field("count", &self.count)
            .field("questions", &self.questions)
            .field("elided", &self.elided)
            .field("run", &self.run)
            .field("dirty", &self.dirty)
            .field("flushed", &self.flushed)
            .field("touched", &self.touched)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// The session update inside an `acp_update`'s payload.
fn update_of(body: &Value) -> Option<&Value> {
    body.pointer("/payload/update")
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

/// The subagent an `acp_update` is of: the child's native session id the
/// collector put on the event (`_view_child`, from the session's roots:
/// `acp_view::Roots`), never read from the payload itself. An event
/// without it is the root's: no roots known means nothing is a child's.
pub fn lineage(event: &EventDto) -> Option<&str> {
    event.body.get("_view_child").and_then(Value::as_str)
}

/// The hash of the event's `payload.sessionId`, as the collector derives a
/// v2 entity's prefix from it: the key of a lineage's entities.
fn lineage_prefix(event: &EventDto) -> String {
    use sha2::{Digest, Sha256};
    let lineage = event
        .body
        .pointer("/payload/sessionId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Sha256::digest(lineage.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn text_block(block: &Value) -> Option<&str> {
    (str_at(block, "type") == Some("text"))
        .then(|| str_at(block, "text"))
        .flatten()
}

fn scoped_id(event: &EventDto, update: &Value, field: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let wire_id = str_at(update, field).filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES)?;
    let session_id = str_at(event.body.get("payload")?, "sessionId")?;
    let prefix: String = Sha256::digest(session_id.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(format!("{prefix}:{wire_id}"))
}

impl Default for Fold {
    fn default() -> Self {
        Self::new()
    }
}

impl Fold {
    /// A fold at the start of a session, or of any group: the next event
    /// it gets is its first.
    pub fn new() -> Self {
        Self::empty(Limits::Group, None)
    }
}

impl<H: Hydrate> Fold<H> {
    fn empty(limits: Limits, hydrator: Option<H>) -> Self {
        Self {
            turn: None,
            group: PREAMBLE.to_string(),
            ordinal: 0,
            items: Items::default(),
            bytes: 0,
            count: 0,
            questions: 0,
            elided: false,
            run: None,
            child_runs: Vec::new(),
            terminal_bytes: HashMap::new(),
            dirty: Vec::new(),
            dirty_set: HashSet::new(),
            flushed: Items::default(),
            flushed_bytes: HashMap::new(),
            touched: Vec::new(),
            addressed: Vec::new(),
            applying: 0,
            ahead: HashMap::new(),
            limits,
            hydrator,
        }
    }

    /// A fold that holds a window of its group's newest items and never
    /// elides, for size or for questions: what `take` hands out must be
    /// kept by the caller, who gives it back through
    /// `hydrate` when an event changes an item the window let go. The
    /// items it holds (`current`) stand in no particular order.
    pub fn windowed(window: Window, hydrate: H) -> Self {
        Self::empty(Limits::Window(window), Some(hydrate))
    }

    /// A windowed fold going on from `state`, its window empty: the next
    /// event it gets follows the last one the fold that gave the state
    /// got, and everything that fold handed out is behind `hydrate`.
    pub fn windowed_from(window: Window, hydrate: H, state: FoldState) -> Self {
        Self {
            turn: state.turn,
            // A state stored by a fold from before `FoldState::default`
            // stood in the preamble names no group: it is the preamble.
            group: if state.group.is_empty() {
                PREAMBLE.to_string()
            } else {
                state.group
            },
            ordinal: state.ordinal,
            questions: state.questions,
            // A windowed fold elides nothing, whatever a state from
            // before that rule says.
            elided: false,
            run: state.run,
            child_runs: state.child_runs,
            ..Self::windowed(window, hydrate)
        }
    }

    /// Where the fold stands in its group (`windowed_from`). Take it after
    /// `take` or `drain`: what they hand out is not in it.
    pub fn state(&self) -> FoldState {
        FoldState {
            turn: self.turn.clone(),
            group: self.group.clone(),
            ordinal: self.ordinal,
            questions: self.questions,
            elided: self.elided,
            run: self.run.clone(),
            child_runs: self.child_runs.clone(),
        }
    }

    /// The current group's turn id; `None` in the preamble.
    pub fn turn(&self) -> Option<&str> {
        self.turn.as_deref()
    }

    /// The current group's items, as they stand.
    pub fn current(&self) -> &Items {
        &self.items
    }

    /// How many items the fold holds: its window's, and those that left
    /// it changed and wait for the next `take`.
    pub fn held(&self) -> usize {
        self.items.len() + self.flushed.len()
    }

    /// Apply one stored event, in `event_id` order. Whether it made or
    /// changed any item.
    pub fn apply(&mut self, event: &EventDto, answerable: &dyn Answerable) -> bool {
        self.touched.clear();
        self.addressed.clear();
        self.applying = event.event_id;
        self.hydrate(event);
        self.event(event, answerable);
        // An event that makes an item, or is about one (changed by it or
        // not), breaks a run of text; one about the run's own item
        // continues it. Whether the event changed the item plays no part,
        // so a fold behind its index, which skips what the index applied
        // already (`skips`), breaks the same runs. An ACP update breaks
        // the run of its own lineage alone (a subagent's text between two
        // of the root's chunks leaves the root's message whole); any other
        // event is the session's and breaks them all.
        let about = |run: Option<&String>| self.touched.iter().chain(&self.addressed).any(|id| Some(id) != run);
        if event.kind == "acp_update" {
            match lineage(event) {
                Some(child) => {
                    if about(self.child_run(child)) {
                        self.child_runs.retain(|(of, _)| of != child);
                    }
                }
                None => {
                    if about(self.run.as_ref()) {
                        self.run = None;
                    }
                }
            }
        } else if about(None) {
            self.run = None;
            self.child_runs.clear();
        }
        if let Limits::Window(window) = self.limits {
            self.evict(window);
        }
        !self.touched.is_empty()
    }

    /// The ids of the items the last `apply` made or changed, each once.
    pub fn touched(&self) -> &[String] {
        &self.touched
    }

    /// Every item made or changed since the last `take`, each once, as it
    /// stands, in the order each first changed.
    pub fn take(&mut self) -> Vec<Item> {
        self.drain().into_iter().map(|(item, _)| item).collect()
    }

    /// `take`, with each terminal's retained output bytes (empty for any
    /// other item): what a `Hydrate` gives back.
    pub fn drain(&mut self) -> Vec<(Item, Vec<u8>)> {
        let mut out = std::mem::take(&mut self.flushed).into_vec();
        for id in self.dirty.drain(..) {
            if let Some(item) = self.items.get(&id) {
                out.push(item.clone());
            }
        }
        self.dirty_set.clear();
        let mut merged = Items::default();
        for item in out {
            if merged.get(&item.id).is_none_or(|old| old.version <= item.version) {
                merged.upsert(item);
            }
        }
        let mut flushed_bytes = std::mem::take(&mut self.flushed_bytes);
        merged
            .into_vec()
            .into_iter()
            .map(|item| {
                let bytes = match self.terminal_bytes.get(&item.id) {
                    Some(bytes) if self.items.get(&item.id).is_some() => bytes.clone(),
                    _ => flushed_bytes.remove(&item.id).unwrap_or_default(),
                };
                (item, bytes)
            })
            .collect()
    }

    /// Let the window's oldest items go until it is within `window`,
    /// keeping the run's item and those the event at hand changed; what
    /// goes and had changed since the last `take` waits there.
    fn evict(&mut self, window: Window) {
        if self.items.len() <= window.items && self.bytes <= window.bytes {
            return;
        }
        let mut gone = HashSet::new();
        let mut items = self.items.len();
        let mut bytes = self.bytes;
        for item in &self.items.items {
            if items <= window.items && bytes <= window.bytes {
                break;
            }
            // A child's run is not kept: its item is read back when the
            // child's next chunk comes, so any number of subagents leave
            // the window its size.
            if self.run.as_deref() == Some(&item.id) || self.touched.contains(&item.id) {
                continue;
            }
            gone.insert(item.id.clone());
            items -= 1;
            bytes = bytes.saturating_sub(weight(item));
        }
        if gone.is_empty() {
            return;
        }
        for item in self.items.remove_all(&gone) {
            self.ahead.remove(&item.id);
            if let Some(bytes) = self.terminal_bytes.remove(&item.id) {
                self.flushed_bytes.insert(item.id.clone(), bytes);
            }
            if self.dirty_set.remove(&item.id) {
                self.flushed.upsert(item);
            }
        }
        self.dirty.retain(|id| !gone.contains(id));
        self.bytes = bytes;
    }

    /// Whether the item is at hand: in the window, or read back into it,
    /// from what left the window since the last `take` (as it stood then,
    /// the latest) or else from where the fold's owner keeps what it
    /// handed out. Only a windowed fold reads back; a whole-group fold
    /// holds its group.
    fn present(&mut self, id: &str) -> bool {
        if self.items.get(id).is_some() {
            return true;
        }
        let kept = match self.flushed.get(id) {
            Some(item) => Some((item.clone(), self.flushed_bytes.remove(id).unwrap_or_default())),
            None => self.hydrator.as_ref().and_then(|hydrate| hydrate.hydrate(id)),
        };
        let Some((item, bytes)) = kept else {
            return false;
        };
        if item.id != id {
            return false;
        }
        // Read back at or past the event at hand: the owner is ahead of
        // this fold. The item is sent as the owner has it (the reader
        // takes the newer version), and its events up to that version
        // are skipped (`skips`) rather than applied twice.
        if item.version >= self.applying {
            self.ahead.insert(id.to_string(), item.version);
            self.touch(id.to_string());
        }
        self.bytes += weight(&item);
        if !bytes.is_empty() {
            self.terminal_bytes.insert(id.to_string(), bytes);
        }
        self.items.upsert(item);
        true
    }

    fn event(&mut self, event: &EventDto, answerable: &dyn Answerable) {
        let body = &event.body;
        let kind = event.kind.as_str();
        if kind == "user_turn" {
            return self.user_turn(event);
        }
        match kind {
            "artifact_published" => {
                match serde_json::from_value(event.body.clone()) {
                    Ok(artifact) => {
                        self.create_ordinal(event, Body::Artifact { artifact });
                    }
                    Err(_) => self.unrecognised(event, "artifact_published"),
                }
                return;
            }
            "pending_opened" => return self.question_opened(event, answerable),
            "answer_submitted" | "answer_result" | "answer_cancelled" | "pending_resolved" | "pending_cancelled" => {
                return self.question_changed(event, answerable);
            }
            _ => {}
        }
        if self.elided {
            return;
        }
        match kind {
            "user_steering" if self.turn.as_deref() == str_at(body, "turn_id") => self.user_content(event),
            "user_steering" => {}
            "background_tasks_finished" => {
                let count = |key: &str| body.get(key).and_then(Value::as_u64).unwrap_or(0);
                self.marker(
                    event,
                    MarkerKind::HostNote,
                    Some("Background tasks finished".into()),
                    Some(format!(
                        "{} succeeded · {} failed · {} cancelled · {} unknown",
                        count("succeeded"),
                        count("failed"),
                        count("cancelled"),
                        count("unknown")
                    )),
                );
            }
            "acp_update" => self.acp_update(event),
            kind if SILENT_EVENTS.contains(&kind) => {}
            "turn_ended" => match (str_at(body, "outcome"), str_at(body, "stop_reason")) {
                (Some("completed"), Some("refusal")) => {
                    // Older hosts recorded an explicit refusal as completed.
                    self.marker(event, MarkerKind::TurnFailed, Some("refusal".into()), None);
                }
                (Some("completed"), _) => {}
                (Some("interrupted"), _) => self.marker(event, MarkerKind::TurnInterrupted, None, None),
                (Some("cancelled"), _) => self.marker(event, MarkerKind::TurnCancelled, None, None),
                (Some("failed"), reason) => {
                    let text = str_at(body, "error").map(str::to_string);
                    let reason = reason.filter(|r| matches!(*r, "refusal" | "auth_required"));
                    self.marker(event, MarkerKind::TurnFailed, reason.map(str::to_owned), text);
                }
                _ => self.unrecognised(event, kind),
            },
            _ => {
                if !self.marker_for(event) {
                    self.unrecognised(event, kind);
                }
            }
        }
    }

    /// A new group begins at a `user_turn`: nothing before it merges with
    /// anything after.
    fn user_turn(&mut self, event: &EventDto) {
        for id in self.dirty.drain(..) {
            if let Some(item) = self.items.get(&id) {
                self.flushed.upsert(item.clone());
            }
        }
        self.dirty_set.clear();
        self.ahead.clear();
        self.group = group_key(event.event_id, str_at(&event.body, "turn_id"));
        self.turn = Some(self.group.clone());
        self.ordinal = 0;
        self.items = Items::default();
        self.bytes = 0;
        self.count = 0;
        self.questions = 0;
        self.elided = false;
        self.run = None;
        self.child_runs.clear();
        self.terminal_bytes.clear();
        self.user_content(event);
    }

    /// A confirmed steering instruction adds an operator message at its admission
    /// without resetting the original turn's plan, tool calls, or ordinal ids.
    fn user_content(&mut self, event: &EventDto) {
        // Collector-written provenance is data, never inferred from display
        // labels. D2 also produces typed Parent turns; plug-in context is a
        // separate block and can never become the outer turn author.
        if event.body.get("origin").is_some_and(|value| {
            !matches!(
                serde_json::from_value::<hennery_proto::plugin::InputOrigin>(value.clone()),
                Ok(hennery_proto::plugin::InputOrigin::Operator {}
                    | hennery_proto::plugin::InputOrigin::Work { .. }
                    | hennery_proto::plugin::InputOrigin::Scheduled { .. }
                    | hennery_proto::plugin::InputOrigin::ExternalClient { .. }
                    | hennery_proto::plugin::InputOrigin::Parent { .. }
                    | hennery_proto::plugin::InputOrigin::ChildReport { .. })
            )
        }) {
            self.unrecognised(event, "unsupported_input_origin");
            return;
        }
        let content = event.body.get("content").cloned().unwrap_or(Value::Null);
        match serde_json::from_value::<Vec<StoredBlock>>(content) {
            Ok(mut content) => {
                let mut user = Vec::new();
                for block in content {
                    if let StoredBlock::PluginContext { startup } = block {
                        if startup
                            .block
                            .as_ref()
                            .is_none_or(|block| block.reference_text().is_ok())
                        {
                            self.create_ordinal(event, Body::PluginContext { startup });
                        } else {
                            self.unrecognised(event, "invalid_plugin_context");
                        }
                    } else {
                        user.push(block)
                    }
                }
                content = user;
                let mut truncated = false;
                for block in &mut content {
                    if let StoredBlock::Text { text } = block {
                        let (kept, cut_off) = cut(text, TEXT_MAX_BYTES);
                        *text = kept;
                        truncated |= cut_off;
                    }
                }
                let origin = event
                    .body
                    .get("origin")
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok());
                self.create_ordinal(
                    event,
                    Body::UserTurn {
                        content,
                        origin,
                        truncated,
                    },
                );
            }
            Err(_) => self.unrecognised(event, "user_turn"),
        }
    }

    /// The divider an event shows as, if it is one.
    fn marker_for(&mut self, event: &EventDto) -> bool {
        let body = &event.body;
        let text = |key: &str| str_at(body, key).map(str::to_string);
        let mut about_turn = None;
        let (kind, reason, shown, from, to) = match event.kind.as_str() {
            "session_parked" => (MarkerKind::Parked, text("reason"), None, None, None),
            "operator_resumed" => (MarkerKind::Resumed, None, None, None, None),
            "operator_closed" => (MarkerKind::Closed, None, None, None, None),
            "host_restarted" => (MarkerKind::HostRestarted, None, None, None, None),
            "presumed_parked" => (MarkerKind::HostOffline, text("reason"), None, None, None),
            "reattached" => (MarkerKind::HostBack, None, None, None, None),
            "turn_ended_synthesized" => (MarkerKind::TurnInterrupted, None, None, None, None),
            "turn_not_delivered" => {
                // Past its cap it names no turn a client could send again.
                if body.get("operator_queued").and_then(Value::as_bool) != Some(true) {
                    about_turn = text("turn_id").filter(|t| !t.is_empty() && t.len() <= ID_MAX_BYTES);
                }
                (MarkerKind::TurnNotDelivered, None, None, None, None)
            }
            "start_not_delivered" => (MarkerKind::StartNotDelivered, None, None, None, None),
            "start_failed" => (MarkerKind::StartFailed, text("code"), text("message"), None, None),
            "adapter_exited" => {
                let number = |key| body.get(key).and_then(Value::as_i64);
                let reason = match (number("code"), number("signal")) {
                    (Some(code), _) => Some(format!("code {code}")),
                    (None, Some(signal)) => Some(format!("signal {signal}")),
                    (None, None) => None,
                };
                (MarkerKind::AdapterExited, reason, text("stderr_tail"), None, None)
            }
            "transcript_gap" => {
                let seq = |key| body.get(key).and_then(Value::as_u64);
                let reason = seq("from_seq")
                    .zip(seq("to_seq"))
                    .map(|(from, to)| format!("{from}..{to}"));
                (MarkerKind::TranscriptGap, reason, None, None, None)
            }
            "host_note" => (MarkerKind::HostNote, text("note"), text("text"), None, None),
            "conflict" => {
                let seq = body.get("seq").and_then(Value::as_u64).map(|s| s.to_string());
                let received = body.get("received").map(|r| json_text(r, NOTE_MAX_BYTES).0);
                (MarkerKind::Conflict, seq, received, None, None)
            }
            "hat_reassigned" => (MarkerKind::HatReassigned, None, None, text("from"), text("to")),
            _ => return false,
        };
        let marker = Marker {
            marker: kind,
            reason: reason.map(|r| clip(&r, CODE_MAX_BYTES)),
            text: shown.map(|t| clip(&t, NOTE_MAX_BYTES)),
            from: from.map(|f| clip(&f, ID_MAX_BYTES)),
            to: to.map(|t| clip(&t, ID_MAX_BYTES)),
            about_turn,
            reset_at_ms: None,
        };
        self.create_ordinal(event, Body::Marker(marker));
        true
    }

    fn marker(&mut self, event: &EventDto, marker: MarkerKind, reason: Option<String>, text: Option<String>) {
        let marker = Marker {
            marker,
            reset_at_ms: if marker == MarkerKind::TurnFailed && reason.is_none() {
                text.as_deref()
                    .and_then(|error| crate::limit::reset_at_ms(error, &event.ts))
            } else {
                None
            },
            reason,
            text: text.map(|t| clip(&t, NOTE_MAX_BYTES)),
            from: None,
            to: None,
            about_turn: None,
        };
        self.create_ordinal(event, Body::Marker(marker));
    }

    fn acp_update(&mut self, event: &EventDto) {
        let Some(update) = update_of(&event.body) else {
            return self.unrecognised(event, "acp_update");
        };
        let kind = str_at(update, "sessionUpdate").unwrap_or_default();
        let label = format!("acp_update/{kind}");
        match kind {
            "user_message" | "user_message_chunk"
                if event.body.pointer("/indexed/acp_protocol").and_then(Value::as_u64) == Some(2) => {}
            "agent_message" | "agent_thought" => {
                if update.get("content").is_none() {
                    return;
                }
                if let Some(id) = str_at(update, "messageId").filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES) {
                    let text: String = update
                        .get("content")
                        .and_then(Value::as_array)
                        .map(|parts| {
                            parts
                                .iter()
                                .filter(|p| str_at(p, "type") == Some("text"))
                                .filter_map(|p| str_at(p, "text"))
                                .collect()
                        })
                        .unwrap_or_default();
                    self.identified_text(event, id, kind == "agent_thought", &text, true);
                } else {
                    self.unrecognised(event, &label);
                }
            }
            "agent_message_chunk" | "agent_thought_chunk" => {
                let content = update.get("content");
                let text = content
                    .filter(|c| str_at(c, "type") == Some("text"))
                    .and_then(|c| str_at(c, "text"));
                match text {
                    None => self.unrecognised(event, &label),
                    // An empty chunk changes nothing.
                    Some("") => {}
                    Some(text) => {
                        if let Some(id) = str_at(update, "messageId").filter(|id| {
                            !id.is_empty()
                                && id.len() <= ID_MAX_BYTES
                                && event.body.pointer("/indexed/acp_protocol").and_then(Value::as_u64) == Some(2)
                        }) {
                            self.identified_text(event, id, kind == "agent_thought_chunk", text, false);
                        } else {
                            self.chunk(event, kind == "agent_thought_chunk", text);
                        }
                    }
                }
            }
            "subagent_update" => self.native_entity(event, update, true, false),
            "session_message" | "session_message_chunk" => {
                self.native_entity(event, update, false, kind == "session_message_chunk")
            }
            "terminal_update" | "terminal_output_chunk" => self.terminal(event, update),
            "tool_call" | "tool_call_update" | "tool_call_content_chunk" => {
                let Some(call_id) =
                    str_at(update, "toolCallId").filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES)
                else {
                    return self.unrecognised(event, &label);
                };
                let id = self.entity_id(event, "tool", call_id);
                if !self.present(&id) {
                    let body = Body::ToolCall(ToolCall {
                        tool_call_id: call_id.to_string(),
                        ..ToolCall::default()
                    });
                    if !self.create(event, id.clone(), body, false) {
                        return;
                    }
                }
                self.change(event, &id, |body| match body {
                    Body::ToolCall(call) => {
                        if kind == "tool_call_content_chunk" {
                            return update
                                .get("content")
                                .is_some_and(|content| tool::append_content(call, content));
                        }
                        if event.body.pointer("/indexed/acp_protocol").and_then(Value::as_u64) == Some(2) {
                            tool::merge_v2(call, update)
                        } else {
                            tool::merge(call, update)
                        }
                    }
                    _ => false,
                });
            }
            "plan" | "plan_update" => {
                let plan = if kind == "plan_update" {
                    update.get("plan").unwrap_or(update)
                } else {
                    update
                };
                let Some(entries) = plan.get("entries").and_then(Value::as_array) else {
                    return self.unrecognised(event, &label);
                };
                // A step with no text is still a step: dropping it would
                // renumber the rest.
                let mut truncated = entries.len() > PLAN_MAX_ENTRIES;
                let entries: Vec<PlanEntry> = entries
                    .iter()
                    .take(PLAN_MAX_ENTRIES)
                    .map(|e| {
                        let (content, cut_off) = cut(str_at(e, "content").unwrap_or_default(), LABEL_MAX_BYTES);
                        truncated |= cut_off;
                        PlanEntry {
                            content,
                            priority: str_at(e, "priority").map(|p| clip(p, CODE_MAX_BYTES)),
                            status: str_at(e, "status").map(|s| clip(s, CODE_MAX_BYTES)),
                        }
                    })
                    .collect();
                let plan_key = scoped_id(event, plan, "planId");
                self.plan_snapshot(event, plan_key, entries, truncated);
            }
            "plan_removed" => {
                if let Some(key) = scoped_id(event, update, "planId") {
                    self.plan_snapshot(event, Some(key), Vec::new(), false);
                }
            }
            "compaction_update" | "compaction_summary_chunk" => self.compaction(event, update, kind),
            "notice" => {
                let said = |key| str_at(update, key).map(str::trim).filter(|s| !s.is_empty());
                let title = said("title").map(|title| clip(title, LABEL_MAX_BYTES));
                let text = match (title, said("description")) {
                    (Some(title), Some(description)) => format!("{title}\n{description}"),
                    (Some(title), None) => title,
                    (None, Some(description)) => description.to_string(),
                    (None, None) => return self.unrecognised(event, &label),
                };
                let severity = str_at(update, "severity")
                    .filter(|s| matches!(*s, "warning" | "error"))
                    .unwrap_or("info");
                self.marker(event, MarkerKind::Notice, Some(severity.into()), Some(text));
            }
            kind if SILENT_UPDATES.contains(&kind) => {}
            _ => self.unrecognised(event, &label),
        }
    }

    /// The item a subagent's chunks are merging into, if any.
    fn child_run(&self, child: &str) -> Option<&String> {
        self.child_runs.iter().find(|(of, _)| of == child).map(|(_, run)| run)
    }

    /// Merge a chunk into the run of its kind, or start one. A chunk past
    /// the cap changes nothing: no new version, no upsert.
    fn chunk(&mut self, event: &EventDto, thinking: bool, text: &str) {
        let child = lineage(event).map(str::to_owned);
        let run = match &child {
            Some(child) => self.child_run(child).cloned(),
            None => self.run.clone(),
        };
        let same_run = match run.clone() {
            Some(id) if self.present(&id) => self.items.get(&id).is_some_and(|item| {
                matches!(
                    (&item.body, thinking),
                    (Body::Thinking(_), true) | (Body::Message(_), false)
                )
            }),
            _ => false,
        };
        if same_run {
            let id = run.expect("a run");
            self.change(event, &id, |body| match body {
                Body::Message(merged) | Body::Thinking(merged) if !merged.truncated => {
                    let (appended, cut_off) = append(&mut merged.text, text, TEXT_MAX_BYTES);
                    merged.truncated |= cut_off;
                    appended > 0 || cut_off
                }
                _ => false,
            });
            return;
        }
        let (text, truncated) = cut(text, TEXT_MAX_BYTES);
        let text = Text { text, truncated };
        let body = if thinking {
            Body::Thinking(text)
        } else {
            Body::Message(text)
        };
        if let Some(id) = self.create_ordinal(event, body) {
            match child {
                Some(child) => {
                    self.child_runs.retain(|(of, _)| *of != child);
                    self.child_runs.push((child, id));
                    if self.child_runs.len() > CHILD_RUNS_MAX {
                        self.child_runs.remove(0);
                    }
                }
                None => self.run = Some(id),
            }
        }
    }

    fn plan_snapshot(&mut self, event: &EventDto, plan_key: Option<String>, entries: Vec<PlanEntry>, truncated: bool) {
        // The key is scoped by the update's session, so a subagent's keyed
        // plan is already its own; a plan without an id is kept under the
        // child's lineage, so it never replaces the root's.
        let id = match (&plan_key, lineage(event)) {
            (Some(key), _) => format!("{}:plan:{key}", self.group),
            (None, Some(_)) => format!("{}:{}:plan", self.group, lineage_prefix(event)),
            (None, None) => format!("{}:plan", self.group),
        };
        let snapshot = Body::Plan {
            entries,
            plan_key,
            truncated,
        };
        if !self.present(&id) {
            self.create(event, id, snapshot, false);
            return;
        }
        self.change(event, &id, |body| {
            let changed = *body != snapshot;
            *body = snapshot;
            changed
        });
    }

    fn compaction(&mut self, event: &EventDto, update: &Value, kind: &str) {
        let chunk = kind == "compaction_summary_chunk";
        let Some(key) = scoped_id(event, update, "compactionId") else {
            if !chunk {
                self.unrecognised(event, "acp_update/compaction_update");
            }
            return;
        };
        let id = format!("acp:compaction:{key}");
        if !self.present(&id)
            && (chunk
                || !self.create(
                    event,
                    id.clone(),
                    Body::Compaction {
                        status: CompactionStatus::InProgress,
                        summary: String::new(),
                        error: None,
                        truncated: false,
                    },
                    false,
                ))
        {
            return;
        }
        self.change(event, &id, |body| {
            let Body::Compaction {
                status,
                summary,
                error,
                truncated,
            } = body
            else {
                return false;
            };
            if chunk {
                if !*truncated && let Some(text) = update.get("content").and_then(text_block) {
                    let (added, cut_off) = append(summary, text, TEXT_MAX_BYTES);
                    *truncated = cut_off;
                    return added > 0 || cut_off;
                }
                return false;
            }
            let before = (*status, summary.clone(), error.clone(), *truncated);
            match update.get("status") {
                Some(Value::Null) => *status = CompactionStatus::InProgress,
                Some(value) => match value.as_str() {
                    Some("started" | "in_progress") => *status = CompactionStatus::InProgress,
                    Some("completed") => *status = CompactionStatus::Completed,
                    Some("failed") => *status = CompactionStatus::Failed,
                    Some("cancelled") => *status = CompactionStatus::Cancelled,
                    _ => {}
                },
                None => {}
            }
            if let Some(value) = update.get("error") {
                *error = value.as_str().map(|message| clip(message, NOTE_MAX_BYTES));
            }
            if let Some(value) = update.get("summary") {
                summary.clear();
                *truncated = false;
                if let Some(blocks) = value.as_array() {
                    for (index, text) in blocks.iter().filter_map(text_block).enumerate() {
                        if index > 0 {
                            *truncated |= append(summary, "\n\n", TEXT_MAX_BYTES).1;
                        }
                        *truncated |= append(summary, text, TEXT_MAX_BYTES).1;
                        if *truncated {
                            break;
                        }
                    }
                }
            }
            let (old_status, old_summary, old_error, old_truncated) = before;
            old_status != *status || old_summary != *summary || old_error != *error || old_truncated != *truncated
        });
    }

    fn entity_id(&self, event: &EventDto, kind: &str, wire_id: &str) -> String {
        let v2 = event.body.pointer("/indexed/acp_protocol").and_then(Value::as_u64) == Some(2);
        if matches!(kind, "subagent" | "session_message") {
            let derived = lineage_prefix(event);
            let prefix = event
                .body
                .get("_view_entity_prefix")
                .and_then(Value::as_str)
                .unwrap_or(&derived);
            return format!("acp:{prefix}:{kind}:{wire_id}");
        }
        if v2 || kind == "terminal" {
            // A child's event without the collector's prefix (an older
            // store, a reader that did not enrich) is keyed under its
            // lineage, the same prefix enrichment derives from its session
            // id; the root's keeps the id events without one always had.
            let derived = lineage_prefix(event);
            let prefix = event
                .body
                .get("_view_entity_prefix")
                .and_then(Value::as_str)
                .unwrap_or(if lineage(event).is_some() { &derived } else { "v2" });
            format!("acp:{prefix}:{kind}:{wire_id}")
        } else if lineage(event).is_some() {
            // A subagent's entity over ACP v1, whose wire id has no session
            // in it: keyed under the child's lineage, apart from the root's
            // entity with the same id.
            format!("{}:{}:{kind}:{wire_id}", self.group, lineage_prefix(event))
        } else {
            format!("{}:{kind}:{wire_id}", self.group)
        }
    }

    fn hydrate(&mut self, event: &EventDto) {
        use base64::Engine;
        let Some(seed) = event.body.get("_view_seed") else {
            return;
        };
        let Ok(item) = serde_json::from_value::<Item>(seed.clone()) else {
            return;
        };
        if self.present(&item.id) {
            return;
        }
        let id = item.id.clone();
        if !self.create(event, id.clone(), item.body.clone(), false) {
            return;
        }
        if let Some(stored) = self.items.get_mut(&id) {
            *stored = item;
            // A seed from before items carried their first event.
            if stored.first_event_id == 0 {
                stored.first_event_id = event.event_id;
            }
            // Whose the item is comes from the event reading it back, as
            // the collector marks it now, never from the snapshot: one
            // stored before items named their subagent, or under another
            // set of roots, is not the root's for that.
            stored.subagent = lineage(event).map(str::to_owned);
        }
        if let Some(raw) = event.body.get("_view_terminal_bytes").and_then(Value::as_str)
            && raw.len() <= TEXT_MAX_BYTES * 2
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(raw)
        {
            self.terminal_bytes
                .insert(id, bytes.into_iter().take(TEXT_MAX_BYTES).collect());
        }
    }

    /// Complete bounded state for collector entity hydration projections.
    pub fn entity_state(&self, event: &EventDto) -> Option<(Item, Vec<u8>)> {
        let update = update_of(&event.body)?;
        let variant = str_at(update, "sessionUpdate")?;
        let (kind, field) = match variant {
            "terminal_update" | "terminal_output_chunk" => ("terminal", "terminalId"),
            "tool_call" | "tool_call_update" | "tool_call_content_chunk" => ("tool", "toolCallId"),
            "agent_message" | "agent_message_chunk" => ("message", "messageId"),
            "agent_thought" | "agent_thought_chunk" => ("thought", "messageId"),
            "subagent_update" => ("subagent", "sessionId"),
            "session_message" | "session_message_chunk" => ("session_message", "messageId"),
            _ => return None,
        };
        let id = self.entity_id(event, kind, str_at(update, field)?);
        Some((
            self.items.get(&id)?.clone(),
            self.terminal_bytes.get(&id).cloned().unwrap_or_default(),
        ))
    }

    fn native_entity(&mut self, event: &EventDto, update: &Value, child: bool, chunk: bool) {
        let kind = if child { "subagent" } else { "session_message" };
        let field = if child { "sessionId" } else { "messageId" };
        let Some(wire_id) = str_at(update, field).filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES) else {
            return self.unrecognised(event, kind);
        };
        if !native::valid(update, child, chunk) {
            return self.unrecognised(event, kind);
        }
        let id = self.entity_id(event, kind, wire_id);
        if !self.present(&id) {
            let body = if child {
                Body::Subagent(crate::item::NativeSubagent {
                    session_id: wire_id.into(),
                    ..Default::default()
                })
            } else {
                Body::SessionMessage(crate::item::SessionMessage {
                    message_id: wire_id.into(),
                    ..Default::default()
                })
            };
            if !self.create(event, id.clone(), body, false) {
                return;
            }
        }
        self.change(event, &id, |body| match body {
            Body::Subagent(value) => native::subagent(value, update),
            Body::SessionMessage(value) => native::message(value, update, chunk),
            _ => false,
        });
    }

    fn terminal(&mut self, event: &EventDto, update: &Value) {
        use base64::Engine;
        let Some(terminal) = str_at(update, "terminalId").filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES)
        else {
            return self.unrecognised(event, "terminal");
        };
        let id = self.entity_id(event, "terminal", terminal);
        if !self.present(&id)
            && !self.create(
                event,
                id.clone(),
                Body::Terminal {
                    terminal_id: terminal.into(),
                    command: None,
                    cwd: None,
                    output: String::new(),
                    exit_code: None,
                    signal: None,
                },
                false,
            )
        {
            return;
        }
        self.addressed.push(id.clone());
        if self.skips(&id, event) {
            return;
        }
        let bytes = update
            .pointer("/output/data")
            .or_else(|| update.get("data"))
            .and_then(Value::as_str);
        let decoded = bytes
            .filter(|text| text.len() <= TEXT_MAX_BYTES * 2)
            .and_then(|encoded| base64::engine::general_purpose::STANDARD.decode(encoded).ok());
        let output_text = if let Some(bytes) = decoded {
            let retained = self.terminal_bytes.entry(id.clone()).or_default();
            if str_at(update, "sessionUpdate") != Some("terminal_output_chunk") {
                retained.clear();
            }
            let remaining = TEXT_MAX_BYTES.saturating_sub(retained.len());
            retained.extend(bytes.into_iter().take(remaining));
            Some(clip(&String::from_utf8_lossy(retained), TEXT_MAX_BYTES))
        } else if update.get("output") == Some(&Value::Null) {
            self.terminal_bytes.remove(&id);
            Some(String::new())
        } else {
            None
        };
        self.change(event, &id, |body| {
            let old = body.clone();
            if let Body::Terminal {
                command,
                cwd,
                output,
                exit_code,
                signal,
                ..
            } = body
            {
                if update.get("command") == Some(&Value::Null) {
                    *command = None;
                }
                if update.get("cwd") == Some(&Value::Null) {
                    *cwd = None;
                }
                if update.get("exitStatus") == Some(&Value::Null) {
                    *exit_code = None;
                    *signal = None;
                }
                if let Some(text) = str_at(update, "command") {
                    *command = Some(clip(text, TEXT_MAX_BYTES));
                }
                if let Some(text) = str_at(update, "cwd") {
                    *cwd = Some(clip(text, LABEL_MAX_BYTES));
                }
                if let Some(text) = output_text {
                    *output = text;
                }
                if let Some(status) = update.get("exitStatus").and_then(Value::as_object) {
                    *exit_code = status.get("exitCode").and_then(Value::as_i64);
                    *signal = status
                        .get("signal")
                        .and_then(Value::as_str)
                        .map(|text| clip(text, CODE_MAX_BYTES));
                }
            }
            *body != old
        });
    }

    fn identified_text(&mut self, event: &EventDto, message_id: &str, thinking: bool, text: &str, replace: bool) {
        let id = self.entity_id(event, if thinking { "thought" } else { "message" }, message_id);
        if self.present(&id) {
            self.change(event, &id, |body| match body {
                Body::Message(value) | Body::Thinking(value) => {
                    let old = value.clone();
                    if replace {
                        let (text, truncated) = cut(text, TEXT_MAX_BYTES);
                        *value = Text { text, truncated };
                    } else if !value.truncated {
                        let (_, truncated) = append(&mut value.text, text, TEXT_MAX_BYTES);
                        value.truncated |= truncated;
                    }
                    *value != old
                }
                _ => false,
            });
        } else {
            let (text, truncated) = cut(text, TEXT_MAX_BYTES);
            let text = Text { text, truncated };
            let body = if thinking {
                Body::Thinking(text)
            } else {
                Body::Message(text)
            };
            self.create(event, id, body, false);
        }
    }

    fn question_opened(&mut self, event: &EventDto, answerable: &dyn Answerable) {
        let body = &event.body;
        let pending = body.pointer("/indexed/pending");
        let kind = pending
            .and_then(|p| p.get("kind"))
            .and_then(|k| serde_json::from_value::<PendingKind>(k.clone()).ok());
        let pending_id = str_at(body, "pending_id").filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES);
        let (Some(pending_id), Some(kind)) = (pending_id, kind) else {
            if !self.elided {
                self.unrecognised(event, "pending_opened");
            }
            return;
        };
        let id = question_id(pending_id);
        // Asked again in its group (a resent fact): nothing changes, so the
        // verdict never goes back to open (the re-confirmation's N-2).
        if self.present(&id) {
            return;
        }
        let option_ids: Option<Vec<String>> = pending
            .and_then(|p| p.get("option_ids"))
            .and_then(|ids| serde_json::from_value(ids.clone()).ok());
        let payload = body.get("payload").unwrap_or(&Value::Null);
        let mut question = Question::asked(pending_id, kind, payload, option_ids.as_deref());
        question.answerable = answerable.answerable(pending_id);
        self.create(event, id, Body::Question(question), true);
    }

    /// A verdict event for a question of this group. One asked in an
    /// earlier group is not this fold's: its item is the collector's
    /// record's (`Question::from_pending`).
    fn question_changed(&mut self, event: &EventDto, answerable: &dyn Answerable) {
        let body = &event.body;
        let Some(pending_id) = str_at(body, "pending_id") else {
            if !self.elided {
                self.unrecognised(event, &event.kind);
            }
            return;
        };
        let reason = body
            .get("reason")
            .and_then(|r| serde_json::from_value::<PendingReason>(r.clone()).ok());
        let (state, answered, delivered) = match event.kind.as_str() {
            "answer_submitted" => (PendingState::Open, true, None),
            "answer_result" => (
                PendingState::Open,
                false,
                body.get("delivered").and_then(Value::as_bool),
            ),
            "pending_resolved" => match str_at(body, "resolution") {
                Some("delivered") => (PendingState::Delivered, false, None),
                Some("cancelled") => (PendingState::Cancelled, false, None),
                _ => (PendingState::Open, false, None),
            },
            _ => (PendingState::Cancelled, false, None),
        };
        let now = answerable.answerable(pending_id);
        self.change(event, &question_id(pending_id), |body| match body {
            Body::Question(question) => {
                if event.kind == "answer_cancelled" {
                    // Only the collector can cancel an undispatched answer.
                    // A handed-off/delivered or closed question never reopens.
                    if question.state != PendingState::Open || question.delivered == Some(true) {
                        return false;
                    }
                    question.answered = false;
                    question.delivered = None;
                    question.answerable = now;
                    return true;
                }
                let mut changed = question.absorb(state, reason, answered, delivered);
                changed |= question.answerable != now;
                question.answerable = now;
                changed
            }
            _ => false,
        });
    }

    fn unrecognised(&mut self, event: &EventDto, update_kind: &str) {
        let (raw, truncated) = json_text(&event.body, RAW_MAX_BYTES);
        let body = Body::Unrecognised(Unrecognised {
            update_kind: clip(update_kind, CODE_MAX_BYTES),
            raw,
            truncated,
        });
        self.create_ordinal(event, body);
    }

    /// Make an item whose id is its group and its place among the group's
    /// ordinal items.
    fn create_ordinal(&mut self, event: &EventDto, body: Body) -> Option<String> {
        let id = format!("{}:{}", self.group, self.ordinal);
        if !self.create(event, id.clone(), body, false) {
            return None;
        }
        self.ordinal += 1;
        Some(id)
    }

    /// Make an item, within the group's budget; past it, the group is
    /// elided instead (once, with a marker) and nothing is made.
    fn create(&mut self, event: &EventDto, id: String, body: Body, question: bool) -> bool {
        let item = Item {
            id: id.clone(),
            version: event.event_id,
            first_event_id: event.event_id,
            turn_id: self.turn.clone(),
            ts: event.ts.clone(),
            entry: None,
            subagent: lineage(event).map(str::to_owned),
            body,
        };
        let weight = weight(&item);
        // A question is made past the byte budget, and after the group is
        // elided, up to its own count: the operator must see what is asked.
        // Each weighs at most `QUESTION_MAX_BYTES`.
        let over = if self.limits != Limits::Group {
            // A windowed fold elides nothing: its window bounds what it
            // holds and its owner keeps the rest (the index; a page pins
            // the open questions it does not hold up to its own cap). An
            // elision would take the rest of the turn out of the index,
            // the stream and every read of them.
            None
        } else if question {
            (self.questions >= GROUP_MAX_QUESTIONS).then_some("questions")
        } else if self.elided {
            return false;
        } else if self.count >= GROUP_MAX_ITEMS {
            Some("items")
        } else {
            (self.bytes + weight > GROUP_MAX_BYTES).then_some("bytes")
        };
        if let Some(reason) = over {
            self.elide(event, reason);
            return false;
        }
        if question {
            self.questions += 1;
        } else {
            self.count += 1;
        }
        self.bytes += weight;
        self.items.upsert(item);
        self.touch(id);
        true
    }

    /// Change an item of the group with `f`, which says whether it changed
    /// anything; only a change raises its version.
    fn change(&mut self, event: &EventDto, id: &str, f: impl FnOnce(&mut Body) -> bool) {
        if !self.present(id) {
            return;
        }
        self.addressed.push(id.to_string());
        if self.skips(id, event) {
            // The content is in the item already (`ahead`).
            return;
        }
        let Some(item) = self.items.get_mut(id) else {
            return;
        };
        let before = weight(item);
        if !f(&mut item.body) {
            return;
        }
        item.version = event.event_id;
        let after = weight(item);
        self.bytes = self.bytes.saturating_sub(before) + after;
        self.touch(id.to_string());
        if self.limits == Limits::Group && self.bytes > GROUP_MAX_BYTES {
            self.elide(event, "bytes");
        }
    }

    /// The group made more than the view holds: say so, once, and make or
    /// change nothing more in it but its questions.
    fn elide(&mut self, event: &EventDto, reason: &str) {
        if self.elided {
            return;
        }
        self.elided = true;
        let id = format!("{}:{}", self.group, self.ordinal);
        self.ordinal += 1;
        let marker = Marker {
            marker: MarkerKind::Elided,
            reason: Some(reason.to_string()),
            text: None,
            from: None,
            to: None,
            about_turn: None,
            reset_at_ms: None,
        };
        self.items.upsert(Item {
            id: id.clone(),
            version: event.event_id,
            first_event_id: event.event_id,
            turn_id: self.turn.clone(),
            ts: event.ts.clone(),
            entry: None,
            subagent: None,
            body: Body::Marker(marker),
        });
        self.touch(id);
    }

    /// Whether `event` is in the item already: read back from an owner
    /// that had applied it (`ahead`).
    fn skips(&self, id: &str, event: &EventDto) -> bool {
        self.ahead.get(id).is_some_and(|&version| event.event_id <= version)
    }

    fn touch(&mut self, id: String) {
        if self.dirty_set.insert(id.clone()) {
            self.dirty.push(id.clone());
        }
        self.touched.push(id);
    }
}

/// Fold `events` (one session's, in `event_id` order, starting at a group's
/// start) into its items, in the order they first appeared.
pub fn fold<'a>(events: impl IntoIterator<Item = &'a EventDto>, answerable: &dyn Answerable) -> Vec<Item> {
    let mut fold = Fold::new();
    for event in events {
        fold.apply(event, answerable);
    }
    fold.take()
}
