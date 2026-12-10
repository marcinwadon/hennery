//! The display fold (frontend §6.1; client view spec §3): stored events in,
//! items out.
//!
//! A session's events are cut into groups at each `user_turn` event; the
//! events before the first form the preamble. Every merge stays inside its
//! group: a chunk run, a tool call's updates, the plan, a question's
//! verdict. So folding from any group's start gives the same items, with
//! the same ids and versions, for the groups it covers as folding the whole
//! session: a page folds only its own turns, and the item stream keeps only
//! the current group in memory. Groups are cut on the `kind` column, which
//! only the collector writes as `user_turn`: no host or agent can forge
//! one (the review's O-3).
//!
//! `apply` changes the state; `take` hands out what changed since the last
//! `take`, each item once and whole, so a page or a resume writes each item
//! out once, not once per chunk (the review's A-6).

use crate::cap::{
    CODE_MAX_BYTES, GROUP_MAX_BYTES, GROUP_MAX_ITEMS, GROUP_MAX_QUESTIONS, ID_MAX_BYTES, LABEL_MAX_BYTES,
    NOTE_MAX_BYTES, PLAN_MAX_ENTRIES, RAW_MAX_BYTES, TEXT_MAX_BYTES, append, clip, cut, json_text,
};
use crate::item::{Body, Item, Marker, MarkerKind, PlanEntry, Question, Text, ToolCall, Unrecognised};
use crate::{question, tool};
use hennery_proto::frames::{PendingKind, PendingReason};
use hennery_proto::rest::{EventDto, PendingState, StoredBlock};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// The key of the preamble group in item ids.
pub const PREAMBLE: &str = "start";

/// ACP metadata updates that make no transcript item and do not break a
/// chunk run. Cursor anchors/capabilities describe protocol positions, not
/// conversation content; their raw events remain available in storage.
pub const SILENT_UPDATES: [&str; 8] = [
    "cursor_update",
    "state_update",
    "replay_complete",
    "available_commands_update",
    "usage_update",
    "session_info_update",
    "current_mode_update",
    "config_option_update",
];

/// Event kinds that make no item: the session's own state, shown by the
/// session list and the header.
pub const SILENT_EVENTS: [&str; 15] = [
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
}

/// What an item weighs held in memory, near enough: its strings' bytes,
/// and a little for the rest. The group's budget sums it.
pub fn weight(item: &Item) -> usize {
    let opt = |s: &Option<String>| s.as_ref().map_or(0, String::len);
    64 + item.id.len()
        + item.ts.len()
        + opt(&item.turn_id)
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
            Body::Terminal {
                terminal_id,
                command,
                cwd,
                output,
                signal,
                ..
            } => terminal_id.len() + opt(command) + opt(cwd) + output.len() + opt(signal),
            Body::Plan { entries, .. } => entries
                .iter()
                .map(|e| e.content.len() + opt(&e.priority) + opt(&e.status) + 16)
                .sum(),
            Body::Question(question) => question.pending_id.len() + question::weight(&question.request),
            Body::Marker(marker) => {
                opt(&marker.reason) + opt(&marker.text) + opt(&marker.from) + opt(&marker.to) + opt(&marker.about_turn)
            }
            Body::Unrecognised(u) => u.update_kind.len() + u.raw.len(),
        }
}

/// The fold's state: the current group's items, and what changed since the
/// last `take`.
#[derive(Debug)]
pub struct Fold {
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
    /// The chunk run being merged into: its item's id.
    run: Option<String>,
    /// The group's tool calls: `toolCallId` to item id.
    tools: HashMap<String, String>,
    terminal_bytes: HashMap<String, Vec<u8>>,
    /// The group's plan's item id.
    plan: Option<String>,
    /// Ids changed since the last `take`, in the order each first changed.
    dirty: Vec<String>,
    dirty_set: HashSet<String>,
    /// What changed in groups that have ended since the last `take`.
    flushed: Vec<Item>,
    /// Ids the event being applied changed.
    touched: Vec<String>,
}

/// The session update inside an `acp_update`'s payload.
fn update_of(body: &Value) -> Option<&Value> {
    body.pointer("/payload/update")
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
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
            tools: HashMap::new(),
            terminal_bytes: HashMap::new(),
            plan: None,
            dirty: Vec::new(),
            dirty_set: HashSet::new(),
            flushed: Vec::new(),
            touched: Vec::new(),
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

    /// Apply one stored event, in `event_id` order. Whether it made or
    /// changed any item.
    pub fn apply(&mut self, event: &EventDto, answerable: &dyn Answerable) -> bool {
        self.touched.clear();
        self.hydrate(event);
        self.event(event, answerable);
        // Only an event that makes or changes an item breaks a run: one
        // that changes the run's own item continues it.
        if self.touched.iter().any(|id| Some(id) != self.run.as_ref()) {
            self.run = None;
        }
        !self.touched.is_empty()
    }

    /// Every item made or changed since the last `take`, each once, as it
    /// stands, in the order each first changed.
    pub fn take(&mut self) -> Vec<Item> {
        let mut out = std::mem::take(&mut self.flushed);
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
        merged.into_vec()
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
                self.flushed.push(item.clone());
            }
        }
        self.dirty_set.clear();
        self.group = group_key(event.event_id, str_at(&event.body, "turn_id"));
        self.turn = Some(self.group.clone());
        self.ordinal = 0;
        self.items = Items::default();
        self.bytes = 0;
        self.count = 0;
        self.questions = 0;
        self.elided = false;
        self.run = None;
        self.tools.clear();
        self.terminal_bytes.clear();
        self.plan = None;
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
        };
        self.create_ordinal(event, Body::Marker(marker));
        true
    }

    fn marker(&mut self, event: &EventDto, marker: MarkerKind, reason: Option<String>, text: Option<String>) {
        let marker = Marker {
            marker,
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
            "terminal_update" | "terminal_output_chunk" => self.terminal(event, update),
            "tool_call" | "tool_call_update" | "tool_call_content_chunk" => {
                let Some(call_id) =
                    str_at(update, "toolCallId").filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES)
                else {
                    return self.unrecognised(event, &label);
                };
                let tool_key = self.entity_id(event, "tool", call_id);
                let id = match self.tools.get(&tool_key) {
                    Some(id) => id.clone(),
                    None => {
                        let id = self.entity_id(event, "tool", call_id);
                        let body = Body::ToolCall(ToolCall {
                            tool_call_id: call_id.to_string(),
                            ..ToolCall::default()
                        });
                        if !self.create(event, id.clone(), body, false) {
                            return;
                        }
                        self.tools.insert(tool_key, id.clone());
                        id
                    }
                };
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
                let explicit_id = str_at(plan, "planId")
                    .filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES)
                    .map(|id| format!("{}:plan:{id}", self.group));
                let id = match explicit_id.as_ref().or(self.plan.as_ref()) {
                    Some(id) => id.clone(),
                    None => {
                        let id = format!("{}:plan", self.group);
                        let body = Body::Plan {
                            entries: Vec::new(),
                            truncated: false,
                        };
                        if !self.create(event, id.clone(), body, false) {
                            return;
                        }
                        self.plan = Some(id.clone());
                        id
                    }
                };
                if self.items.get(&id).is_none() {
                    self.create(
                        event,
                        id.clone(),
                        Body::Plan {
                            entries: Vec::new(),
                            truncated: false,
                        },
                        false,
                    );
                }
                self.change(event, &id, |body| {
                    let new = Body::Plan { entries, truncated };
                    let changed = *body != new;
                    *body = new;
                    changed
                });
            }
            kind if SILENT_UPDATES.contains(&kind) => {}
            _ => self.unrecognised(event, &label),
        }
    }

    /// Merge a chunk into the run of its kind, or start one. A chunk past
    /// the cap changes nothing: no new version, no upsert.
    fn chunk(&mut self, event: &EventDto, thinking: bool, text: &str) {
        let same_run = self
            .run
            .as_deref()
            .and_then(|id| self.items.get(id))
            .is_some_and(|item| {
                matches!(
                    (&item.body, thinking),
                    (Body::Thinking(_), true) | (Body::Message(_), false)
                )
            });
        if same_run {
            let id = self.run.clone().expect("a run");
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
            self.run = Some(id);
        }
    }

    fn entity_id(&self, event: &EventDto, kind: &str, wire_id: &str) -> String {
        let v2 = event.body.pointer("/indexed/acp_protocol").and_then(Value::as_u64) == Some(2);
        if v2 || kind == "terminal" {
            let prefix = event
                .body
                .get("_view_entity_prefix")
                .and_then(Value::as_str)
                .unwrap_or("v2");
            format!("acp:{prefix}:{kind}:{wire_id}")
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
        if self.items.get(&item.id).is_some() {
            return;
        }
        let id = item.id.clone();
        if let Body::ToolCall(_) = &item.body {
            self.tools.insert(id.clone(), id.clone());
        }
        if !self.create(event, id.clone(), item.body.clone(), false) {
            return;
        }
        if let Some(stored) = self.items.get_mut(&id) {
            *stored = item;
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
            _ => return None,
        };
        let id = self.entity_id(event, kind, str_at(update, field)?);
        Some((
            self.items.get(&id)?.clone(),
            self.terminal_bytes.get(&id).cloned().unwrap_or_default(),
        ))
    }

    fn terminal(&mut self, event: &EventDto, update: &Value) {
        use base64::Engine;
        let Some(terminal) = str_at(update, "terminalId").filter(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES)
        else {
            return self.unrecognised(event, "terminal");
        };
        let id = self.entity_id(event, "terminal", terminal);
        if self.items.get(&id).is_none()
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
        if self.items.get(&id).is_some() {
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
        if self.items.get(&id).is_some() {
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
            turn_id: self.turn.clone(),
            ts: event.ts.clone(),
            body,
        };
        let weight = weight(&item);
        // A question is made past the byte budget, and after the group is
        // elided, up to its own count: the operator must see what is asked.
        // Each weighs at most `QUESTION_MAX_BYTES`.
        let over = if question {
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
        if self.bytes > GROUP_MAX_BYTES {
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
        };
        self.items.upsert(Item {
            id: id.clone(),
            version: event.event_id,
            turn_id: self.turn.clone(),
            ts: event.ts.clone(),
            body: Body::Marker(marker),
        });
        self.touch(id);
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
