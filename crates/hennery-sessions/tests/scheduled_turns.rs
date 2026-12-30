//! Turns a session schedules for itself: limits, release and delivery.
use hennery_kernel::hosts::{Enrollment, Hosts};
use hennery_proto::{
    frames::{AgentIsolation, Capabilities, Capability, CollectorFrame, ParkReason, SessionBody, TurnOutcome},
    rest::ScheduledTurn,
};
use hennery_sessions::{content, hub::Hub, store::Store};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{cell::Cell, sync::Arc};
use tokio::sync::mpsc::UnboundedReceiver;

/// Any time: the store takes the clock from its caller.
const NOW: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;

struct World {
    dir: tempfile::TempDir,
    store: Store,
    hat: String,
    seq: Cell<u64>,
}
impl World {
    /// An active session in a hat that lets it schedule.
    fn new() -> Self {
        let w = Self::off();
        assert_eq!(w.store.hat_scheduled_turns(&w.hat, Some(true)).unwrap(), Some(true));
        w
    }
    fn off() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let hosts = Hosts::open(&db).unwrap();
        hosts
            .register(
                "host",
                &Enrollment {
                    public_key: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".into(),
                    name: "fixture".into(),
                    host_version: "fixture".into(),
                    platform: "fixture".into(),
                },
                0,
            )
            .unwrap();
        let hat = hosts.host("host").unwrap().unwrap().default_hat_id;
        let store = Store::open(&db).unwrap();
        store
            .create_session("session", "host", "fake", "/project", &hat, None)
            .unwrap();
        let w = Self {
            dir,
            store,
            hat,
            seq: Cell::new(0),
        };
        w.emit(SessionBody::session_started("start", "agent-session"));
        w
    }
    fn conn(&self) -> Connection {
        Connection::open(self.dir.path().join("hennery.db")).unwrap()
    }
    fn emit(&self, body: SessionBody) {
        self.seq.set(self.seq.get() + 1);
        self.store.ingest("session", self.seq.get(), &body).unwrap();
    }
    fn schedule(&self, text: &str, minutes: i64) -> String {
        self.store
            .schedule_turn("session", text, NOW + minutes * MINUTE, NOW)
            .unwrap()
    }
    fn waiting(&self) -> Vec<ScheduledTurn> {
        self.store.scheduled_turns("session").unwrap()
    }
    fn texts(&self) -> Vec<String> {
        self.waiting().into_iter().map(|turn| turn.text).collect()
    }
    fn release(&self, hub: &Hub, minutes: i64) {
        self.store.release_scheduled_turns(hub, NOW + minutes * MINUTE).unwrap();
    }
    fn queued(&self) -> usize {
        self.store.operator_prompt_queue("session").unwrap().len()
    }
    fn dispatch(&self, hub: &Hub) -> bool {
        self.store
            .dispatch_operator_prompt("session", hub, &mut None, None)
            .unwrap()
    }
    fn start(&self, request: &str, turn: &str) {
        self.emit(SessionBody::TurnStarted {
            request_id: request.into(),
            turn_id: turn.into(),
        });
    }
    fn end(&self, turn: &str, outcome: TurnOutcome, error: Option<String>) {
        self.emit(SessionBody::TurnEnded {
            usage: None,
            turn_id: turn.into(),
            outcome,
            stop_reason: None,
            error,
        });
    }
    /// The due turn from release to its end. Returns the text the host got.
    fn round(&self, hub: &Hub, rx: &mut UnboundedReceiver<CollectorFrame>, minutes: i64) -> Option<String> {
        self.release(hub, minutes);
        if !self.dispatch(hub) {
            return None;
        }
        let (request, turn, text) = prompt(rx);
        self.start(&request, &turn);
        self.end(&turn, TurnOutcome::Completed, None);
        Some(text)
    }
    fn operator_turn(&self, turn: &str) {
        assert!(self.store.open_prompt("session", turn, &checked("hello")).unwrap());
        self.start(turn, turn);
        self.end(turn, TurnOutcome::Completed, None);
    }
    fn user_turns(&self) -> Vec<Value> {
        let events = self.store.events("session", 0, 1000).unwrap();
        events
            .into_iter()
            .filter(|event| event.kind == "user_turn")
            .map(|event| event.body)
            .collect()
    }
}
fn checked(text: &str) -> content::Checked {
    content::check(vec![json!({"type":"text","text":text})]).unwrap()
}
fn host() -> (Arc<Hub>, UnboundedReceiver<CollectorFrame>) {
    let hub = Arc::new(Hub::new());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let caps = Capabilities(vec![Capability::DelegationConfig, Capability::OperatorResume]);
    let reg = hub.register("host", tx, caps, AgentIsolation::default()).unwrap();
    hub.mark_ready("host", reg.conn_id);
    (hub, rx)
}
fn prompt(rx: &mut UnboundedReceiver<CollectorFrame>) -> (String, String, String) {
    let CollectorFrame::Prompt {
        request_id,
        turn_id,
        content,
        ..
    } = rx.try_recv().unwrap()
    else {
        panic!("expected prompt")
    };
    (request_id, turn_id, content[0]["text"].as_str().unwrap().into())
}
fn code(result: anyhow::Result<impl std::fmt::Debug>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn a_hat_does_not_let_its_sessions_schedule_until_the_operator_says_so() {
    let w = World::off();
    assert_eq!(w.store.hat_scheduled_turns(&w.hat, None).unwrap(), Some(false));
    assert_eq!(w.store.hat_scheduled_turns("missing", Some(true)).unwrap(), None);
    let ask = || w.store.schedule_turn("session", "look", NOW + 15 * MINUTE, NOW);
    assert!(!w.store.may_schedule_turns("session").unwrap());
    assert_eq!(code(ask()), "scheduling_disabled");
    w.store.hat_scheduled_turns(&w.hat, Some(true)).unwrap();
    assert!(w.store.may_schedule_turns("session").unwrap());
    ask().unwrap();
    let reopened = Store::open(&w.dir.path().join("hennery.db")).unwrap();
    assert_eq!(reopened.hat_scheduled_turns(&w.hat, None).unwrap(), Some(true));
    assert_eq!(reopened.scheduled_turns("session").unwrap().len(), 1);
}

#[test]
fn a_delegated_child_does_not_schedule() {
    let w = World::new();
    w.conn().execute("UPDATE sessions SET delegated_child=1", []).unwrap();
    assert!(!w.store.may_schedule_turns("session").unwrap());
    let ask = w.store.schedule_turn("session", "look", NOW + 15 * MINUTE, NOW);
    assert_eq!(code(ask), "scheduling_disabled");
}

#[test]
fn time_text_and_number_have_limits() {
    let w = World::new();
    let ask = |text: &str, ahead: i64| w.store.schedule_turn("session", text, NOW + ahead, NOW);
    let month = 30 * 24 * 60 * MINUTE;
    for ahead in [-MINUTE, 0, MINUTE / 2, month + MINUTE] {
        assert_eq!(code(ask("look", ahead)), "schedule_time", "{ahead}");
    }
    assert_eq!(code(ask("  \n", 5 * MINUTE)), "empty_prompt");
    assert_eq!(code(ask(&"x".repeat(16 * 1024 + 1), 5 * MINUTE)), "schedule_text");
    ask("latest", month).unwrap();
    for minutes in 1..=4 {
        w.schedule(&format!("look {minutes}"), minutes);
    }
    assert_eq!(code(ask("one more", 5 * MINUTE)), "schedule_limit");
    assert_eq!(w.texts(), ["look 1", "look 2", "look 3", "look 4", "latest"]);
}

#[test]
fn a_repeated_call_does_not_schedule_twice() {
    let w = World::new();
    let first = w.schedule("look", 15);
    let again = w
        .store
        .schedule_turn("session", "look", NOW + 15 * MINUTE + 2000, NOW + 2000);
    assert_eq!(again.unwrap(), first);
    w.schedule("look", 30);
    assert_eq!(w.waiting().len(), 2);
}

#[test]
fn a_due_turn_runs_once_as_the_sessions_own_input() {
    let w = World::new();
    let (hub, mut rx) = host();
    let id = w.schedule("Check the PR", 15);
    w.release(&hub, 14);
    assert_eq!((w.waiting().len(), w.queued()), (1, 0));
    assert_eq!(w.round(&hub, &mut rx, 15).as_deref(), Some("Check the PR"));
    assert!(w.waiting().is_empty());
    assert_eq!(w.round(&hub, &mut rx, 60), None);
    let turns = w.user_turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["origin"], json!({"kind":"scheduled","schedule_id":id}));
}

#[test]
fn several_that_are_due_run_one_after_the_other_in_order_of_time() {
    let w = World::new();
    let (hub, mut rx) = host();
    w.schedule("second", 20);
    w.schedule("first", 10);
    w.schedule("later", 90);
    w.release(&hub, 60);
    assert_eq!((w.texts().len(), w.queued()), (2, 1));
    assert_eq!(w.round(&hub, &mut rx, 60).as_deref(), Some("first"));
    assert_eq!(w.round(&hub, &mut rx, 60).as_deref(), Some("second"));
    assert_eq!(w.round(&hub, &mut rx, 60), None);
    assert_eq!(w.texts(), ["later"]);
}

#[test]
fn the_operators_message_neither_cancels_nor_waits_for_a_scheduled_turn() {
    let w = World::new();
    let (hub, mut rx) = host();
    w.schedule("Check the PR", 15);
    assert!(!w.store.prompt_must_queue("session").unwrap());
    w.operator_turn("mine");
    assert_eq!(w.texts(), ["Check the PR"]);
    // A message that is queued goes first; the due turn follows it.
    w.store
        .enqueue_operator_prompt("session", &checked("me first"))
        .unwrap();
    w.release(&hub, 15);
    assert_eq!(w.texts(), ["Check the PR"]);
    assert!(w.dispatch(&hub));
    let (request, turn, text) = prompt(&mut rx);
    assert_eq!(text, "me first");
    w.start(&request, &turn);
    w.release(&hub, 15);
    assert_eq!(w.texts(), ["Check the PR"], "it waits for the turn that runs");
    w.end(&turn, TurnOutcome::Completed, None);
    assert_eq!(w.round(&hub, &mut rx, 15).as_deref(), Some("Check the PR"));
}

#[test]
fn an_absent_host_gets_the_turn_once_when_it_is_back() {
    let w = World::new();
    w.schedule("Check the PR", 15);
    let away = Hub::new();
    for minutes in [15, 30, 600] {
        w.release(&away, minutes);
        assert_eq!((w.waiting().len(), w.queued()), (1, 0));
    }
    let (hub, mut rx) = host();
    assert_eq!(w.round(&hub, &mut rx, 601).as_deref(), Some("Check the PR"));
    assert_eq!(w.round(&hub, &mut rx, 602), None);
}

#[test]
fn it_wakes_an_idle_parked_session_but_not_one_parked_by_hand() {
    let w = World::new();
    let (hub, _rx) = host();
    let park = || {
        w.emit(SessionBody::SessionParked {
            reason: ParkReason::Idle,
        })
    };
    w.store.record_park_request("session").unwrap();
    park();
    let id = w.schedule("Check the PR", 15);
    w.release(&hub, 20);
    assert_eq!((w.waiting().len(), w.queued()), (1, 0));
    let row = w.store.family_summary("session").unwrap().unwrap();
    assert_eq!(row.next_scheduled_at, None, "no time promised while it is held");
    // "Run now" is the operator's word, as a new message is.
    w.store.run_scheduled_turn("session", &id, NOW + MINUTE).unwrap();
    w.release(&hub, 1);
    assert_eq!((w.waiting().len(), w.queued()), (0, 1));

    let w = World::new();
    w.emit(SessionBody::SessionParked {
        reason: ParkReason::Idle,
    });
    w.schedule("Check the PR", 15);
    w.release(&hub, 15);
    assert_eq!((w.waiting().len(), w.queued()), (0, 1), "the queue resumes it");
}

#[test]
fn turning_the_hat_off_cancels_what_waits_and_what_the_host_does_not_have() {
    let w = World::new();
    let (hub, mut rx) = host();
    w.schedule("released", 1);
    w.schedule("waiting", 15);
    w.release(&hub, 1);
    assert_eq!((w.waiting().len(), w.queued()), (1, 1));
    let mine = w.store.enqueue_operator_prompt("session", &checked("mine")).unwrap();
    assert_eq!(w.store.hat_scheduled_turns(&w.hat, Some(false)).unwrap(), Some(false));
    assert!(w.waiting().is_empty());
    let queue = w.store.operator_prompt_queue("session").unwrap();
    assert_eq!(queue.len(), 1, "the operator's message stays");
    assert_eq!(queue[0].id, mine);
    assert!(w.dispatch(&hub));
    assert_eq!(prompt(&mut rx).2, "mine");
}

/// The switch is read again where the turn opens, whoever turned it off.
#[test]
fn a_released_turn_does_not_run_in_a_hat_that_no_longer_permits_it() {
    let w = World::new();
    let (hub, mut rx) = host();
    w.schedule("released", 1);
    w.release(&hub, 1);
    w.conn().execute("DELETE FROM hat_scheduled_turns", []).unwrap();
    assert!(!w.dispatch(&hub));
    assert!(rx.try_recv().is_err());
    let queue = w.store.operator_prompt_queue("session").unwrap();
    assert_eq!(queue[0].state, "failed");
    assert!(queue[0].reason.as_ref().unwrap().contains("no longer lets sessions"));
}

#[test]
fn closing_deleting_or_moving_the_session_cancels_what_waits() {
    let w = World::new();
    w.schedule("look", 15);
    w.store.record_close_request("session").unwrap();
    assert!(w.waiting().is_empty());

    for change in ["lifecycle='archived'", "lifecycle='closed'", "hat_id='other'"] {
        let w = World::new();
        w.schedule("look", 15);
        let conn = w.conn();
        conn.execute(
            "INSERT INTO hats(id,owner_id,name,colour,created_at) VALUES ('other',?1,'Other','#123456',0)",
            [w.store.owner_id()],
        )
        .unwrap();
        conn.execute(&format!("UPDATE sessions SET {change}"), []).unwrap();
        assert!(w.waiting().is_empty(), "{change}");
    }
}

#[test]
fn the_operator_edits_runs_and_cancels() {
    let w = World::new();
    let (hub, mut rx) = host();
    let id = w.schedule("Check the PR", 15);
    let edit = |at: i64, text: &str, now: i64| w.store.edit_scheduled_turn("session", &id, at, text, now);
    assert_eq!(code(edit(NOW, "x", NOW)), "schedule_time");
    assert_eq!(code(edit(NOW + 15 * MINUTE, " ", NOW)), "empty_prompt");
    edit(NOW + 20 * MINUTE, "Check the PR", NOW).unwrap();
    assert!(!w.waiting()[0].edited, "only the time changed");
    // Overdue, its text can still change without a new time.
    edit(NOW + 20 * MINUTE, "Check both PRs", NOW + 25 * MINUTE).unwrap();
    let turn = &w.waiting()[0];
    assert_eq!(
        (turn.at, turn.text.as_str(), turn.edited),
        (NOW + 20 * MINUTE, "Check both PRs", true)
    );
    w.store.run_scheduled_turn("session", &id, NOW).unwrap();
    assert_eq!(w.round(&hub, &mut rx, 0).as_deref(), Some("Check both PRs"));
    assert_eq!(
        w.user_turns()[0]["origin"]["kind"],
        "scheduled",
        "edited, it is still the agent's"
    );
    for gone in [
        edit(NOW + 20 * MINUTE, "x", NOW),
        w.store.run_scheduled_turn("session", &id, NOW),
        w.store.cancel_scheduled_turn("session", &id),
    ] {
        assert_eq!(code(gone), "scheduled_turn_gone");
    }
    let id = w.schedule("Again", 15);
    assert_eq!(code(w.store.cancel_scheduled_turn("other", &id)), "scheduled_turn_gone");
    w.store.cancel_scheduled_turn("session", &id).unwrap();
    assert!(w.waiting().is_empty());
}

#[test]
fn turns_in_a_row_count_from_the_operators_last_message() {
    let w = World::new();
    let (hub, mut rx) = host();
    w.operator_turn("mine");
    for round in 1..=3 {
        w.schedule("look", 15);
        assert_eq!(w.waiting()[0].in_a_row, round);
        assert!(w.round(&hub, &mut rx, 15).is_some());
    }
    w.schedule("look", 15);
    w.schedule("and later", 30);
    let rows: Vec<u32> = w.waiting().iter().map(|turn| turn.in_a_row).collect();
    assert_eq!(rows, [4, 5]);
    w.operator_turn("mine again");
    let rows: Vec<u32> = w.waiting().iter().map(|turn| turn.in_a_row).collect();
    assert_eq!(rows, [1, 2]);
}

#[test]
fn a_usage_limit_does_not_end_the_loop_where_the_hat_continues() {
    let w = World::new();
    let (hub, mut rx) = host();
    w.store.hat_auto_continue(&w.hat, Some(true)).unwrap();
    w.schedule("Check the PR", 15);
    w.release(&hub, 15);
    assert!(w.dispatch(&hub));
    let (request, turn, _) = prompt(&mut rx);
    w.start(&request, &turn);
    let reset = hennery_kernel::secret::unix_now() + 3600;
    let limit = json!({"errorKind":"rate_limit","rateLimit":{"status":"rejected","resetsAt":reset}}).to_string();
    w.end(&turn, TurnOutcome::Failed, Some(limit));
    assert_eq!(w.queued(), 1);
    w.conn()
        .execute("UPDATE session_dispatch_queue SET retry_after=0", [])
        .unwrap();
    assert!(w.dispatch(&hub));
    let (request, turn, text) = prompt(&mut rx);
    assert!(text.starts_with("Continue the interrupted task"));
    w.start(&request, &turn);
    let turns = w.user_turns();
    assert_eq!(turns[1]["origin"], turns[0]["origin"], "never the operator's");
}

#[test]
fn a_scheduled_turn_notifies_only_when_it_fails() {
    for (outcome, notifies) in [(TurnOutcome::Completed, false), (TurnOutcome::Failed, true)] {
        let w = World::new();
        let (hub, mut rx) = host();
        w.schedule("Check the PR", 15);
        w.release(&hub, 15);
        assert!(w.dispatch(&hub));
        let (request, turn, _) = prompt(&mut rx);
        w.start(&request, &turn);
        let ended = SessionBody::TurnEnded {
            usage: None,
            turn_id: turn,
            outcome,
            stop_reason: None,
            error: None,
        };
        let ingested = w.store.ingest_fact("session", 99, &ended).unwrap();
        let (push, mut notices) = hennery_kernel::push::Push::new();
        w.store.route_push_edge(&ingested.edge.unwrap(), &push).unwrap();
        assert_eq!(notices.try_recv().is_some(), notifies, "{outcome:?}");
    }
}

#[test]
fn a_change_announces_itself_and_shows_in_the_sessions_row() {
    let w = World::new();
    let hub = Hub::new();
    let mut events = hub.subscribe();
    let mut announced = || {
        w.store.flush_prompt_queue_changes(&hub).unwrap();
        events.try_recv().is_ok_and(|event| event.kind == "queue_changed")
    };
    announced();
    let next = || w.store.family_summary("session").unwrap().unwrap().next_scheduled_at;
    assert_eq!(next(), None);
    w.schedule("later", 30);
    let id = w.schedule("sooner", 15);
    assert!(announced());
    assert_eq!(next(), Some(NOW + 15 * MINUTE));
    w.store.cancel_scheduled_turn("session", &id).unwrap();
    assert!(announced());
    assert_eq!(next(), Some(NOW + 30 * MINUTE));
    assert!(!announced());
    let owner = w.store.owner_id();
    let rows: i64 = w
        .conn()
        .query_row(
            "SELECT count(*) FROM scheduled_turns WHERE owner_id=?1",
            params![owner],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
}
