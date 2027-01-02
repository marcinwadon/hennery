#![cfg(test)]

use super::*;
use serde_json::json;

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    hat: String,
    ticket: Ticket,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hennery.db")).unwrap();
        let hat: String = store
            .conn()
            .query_row("SELECT id FROM hats WHERE owner_id=?1", [store.owner_id()], |r| {
                r.get(0)
            })
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO hosts(id,owner_id,name,public_key,platform,host_version,default_hat_id,created_at)
            VALUES('host',?1,'host','key','linux','test',?2,0)",
                params![store.owner_id(), hat],
            )
            .unwrap();
        store.conn().execute("INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency) VALUES(?1,?2,'alpha','host','codex','/scratch',1,1)",params![store.owner_id(),hat]).unwrap();
        let input =
            serde_json::from_value(json!({"title":"Build the report","project":"alpha","request_key":"init"})).unwrap();
        let ticket = store.create_ticket(&hat, "operator", &input).unwrap();
        Self {
            dir,
            store,
            hat,
            ticket,
        }
    }
    fn assign(&self) {
        self.store
            .assign_work(&self.hat, "alpha", &self.ticket.id, "host")
            .unwrap();
    }
    fn ticket(&self) -> Ticket {
        self.store.get_ticket(&self.hat, &self.ticket.id).unwrap()
    }
    fn session(&self) -> String {
        self.store
            .conn()
            .query_row(
                "SELECT session_id FROM work_attempts ORDER BY generation DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }
    fn count(&self) -> i64 {
        self.store
            .conn()
            .query_row("SELECT count(*) FROM work_attempts", [], |row| row.get(0))
            .unwrap()
    }
}

#[test]
fn reconciliation_reuses_a_committed_launch_and_recovers_only_a_confirmed_park() {
    let f = Fixture::new();
    f.assign();
    let reopened = Store::open(&f.dir.path().join("hennery.db")).unwrap();
    reopened.reconcile_work(|_| false).unwrap();
    reopened.assign_work(&f.hat, "alpha", &f.ticket.id, "host").unwrap();
    assert_eq!(f.count(), 1);
    let first = f.session();
    assert_eq!(f.ticket().status, "working");
    {
        let mut c = f.store.conn();
        let tx = c.transaction().unwrap();
        assert!(matches!(
            f.store.independent_origin_in(&tx, &first, &first).unwrap(),
            Some(InputOrigin::Work { .. })
        ));
    }
    f.store
        .conn()
        .execute(
            "UPDATE sessions SET lifecycle='parked',presumed_parked=1 WHERE id=?1",
            [&first],
        )
        .unwrap();
    f.store.reconcile_work(|_| false).unwrap();
    f.assign();
    assert_eq!(f.session(), first);
    f.store
        .conn()
        .execute("UPDATE sessions SET presumed_parked=0 WHERE id=?1", [&first])
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "queued");
    f.assign();
    assert_ne!(f.session(), first);
    assert_eq!(f.count(), 2);
    let mut c = f.store.conn();
    let tx = c.transaction().unwrap();
    assert!(f.store.independent_origin_in(&tx, &first, &first).unwrap().is_none());
}

#[test]
fn reconnect_before_attach_preserves_the_original_unsent_work_reservation() {
    for sent in [false, true] {
        let f = Fixture::new();
        f.assign();
        let id = f.session();
        if sent {
            f.store
                .conn()
                .execute("UPDATE session_attach_evidence SET launch_sent=1", [])
                .unwrap();
        }
        f.store.reconcile_host("host", &[]).unwrap();
        assert_eq!(
            f.store.find_session(&id).unwrap().unwrap().lifecycle,
            if sent { "failed" } else { "starting" }
        );
        if !sent {
            f.store.reconcile_work(|_| true).unwrap();
            assert_eq!(f.ticket().status, "working");
            assert_eq!(f.count(), 1);
        }
    }
}

#[test]
fn interrupted_external_effect_blocks_and_old_session_loses_authority() {
    let f = Fixture::new();
    f.assign();
    let first = f.session();
    f.store
        .conn()
        .execute(
            "UPDATE work_attempts SET effect_pending=1,checkpoint='Submitted the request' WHERE session_id=?1",
            [&first],
        )
        .unwrap();
    f.store
        .conn()
        .execute("UPDATE sessions SET lifecycle='parked' WHERE id=?1", [&first])
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "blocked");
    f.assign();
    assert_eq!(f.count(), 1);
    let c = f.store.conn();
    assert_eq!(
        c.query_row("SELECT count(*) FROM work_current_assignments", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn observed_wait_wakes_after_deadline_with_existing_checkpoint() {
    let f = Fixture::new();
    f.assign();
    let t = f.ticket();
    f.store
        .update_ticket(
            &f.hat,
            &t.id,
            "session:test",
            &UpdateTicket {
                expected_version: t.version,
                request_key: "wait".into(),
                status: Some("waiting".into()),
                next_action: Some("Verify the delivery".into()),
                ..Default::default()
            },
        )
        .unwrap();
    f.store
        .conn()
        .execute(
            "UPDATE work_attempts SET budget=8,next_check=unixepoch()-1,checkpoint='Waiting for delivery'",
            [],
        )
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "queued");
    f.assign();
    assert_eq!(
        f.ticket().next_action,
        "Scheduled observation is due. Recheck the recorded condition."
    );
    assert_eq!(f.count(), 2);
    assert_eq!(f.ticket().status, "working");
}

#[test]
fn pending_runtime_permission_stays_on_its_session_and_resumes_after_answer() {
    let f = Fixture::new();
    f.assign();
    let session = f.session();
    f.store
        .conn()
        .execute("UPDATE sessions SET lifecycle='active' WHERE id=?1", [&session])
        .unwrap();
    f.store.conn().execute("INSERT INTO pending(owner_id,session_id,pending_id,kind,payload,state,opened_at) VALUES(?1,?2,'permission-1','permission','{}','open','now')",params![f.store.owner_id(),session]).unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    let blocked = f.ticket();
    assert_eq!(blocked.status, "blocked");
    assert!(blocked.next_action.contains("permission"));
    let reopened = Store::open(&f.dir.path().join("hennery.db")).unwrap();
    reopened.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().version, blocked.version);
    f.store
        .conn()
        .execute(
            "UPDATE pending SET state='answered' WHERE pending_id='permission-1'",
            [],
        )
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "working");
    f.assign();
    assert_eq!(f.session(), session);
    assert_eq!(f.count(), 1);
}

#[test]
fn operator_must_resolve_the_last_effect_and_stale_answers_cannot_restart_work() {
    let f = Fixture::new();
    f.assign();
    let session = f.session();
    f.store
        .conn()
        .execute(
            "UPDATE work_attempts SET effect_pending=1 WHERE session_id=?1",
            [&session],
        )
        .unwrap();
    f.store
        .conn()
        .execute("UPDATE sessions SET lifecycle='parked' WHERE id=?1", [&session])
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    let blocked = f.ticket();
    let mut input =
        json!({"request_key":"decision","expected_version":blocked.version,"answer":"Matched the remote operation ID"});
    let answer = |v: &serde_json::Value| {
        api::answer_ticket(
            &f.store,
            &f.hat,
            &blocked.id,
            serde_json::from_value(v.clone()).unwrap(),
        )
    };
    assert!(answer(&input).is_err());
    input["effect_resolution"] = json!("verified_applied");
    input["expected_version"] = json!(blocked.version - 1);
    assert!(answer(&input).is_err());
    input["expected_version"] = json!(blocked.version);
    let queued = answer(&input).unwrap();
    assert_eq!(queued.status, "queued");
    assert_eq!(answer(&input).unwrap().version, queued.version);
    f.assign();
    let working = f.ticket();
    assert!(working.next_action.contains("Use the existing result"));
    assert!(working.next_action.contains("Matched the remote operation ID"));
}

#[test]
fn paused_assignment_cannot_deliver_a_queued_permission_after_reconnect() {
    use crate::store::AnswerSubmission;
    use hennery_proto::rest::AnswerRequest;
    let f = Fixture::new();
    f.assign();
    let session = f.session();
    f.store
        .conn()
        .execute("UPDATE sessions SET lifecycle='active' WHERE id=?1", [&session])
        .unwrap();
    f.store.conn().execute("INSERT INTO pending(owner_id,session_id,pending_id,kind,payload,option_ids,state,opened_at) VALUES(?1,?2,'p','permission','{}','[\"allow\"]','open','now')",params![f.store.owner_id(),session]).unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    let blocked = f.ticket();
    assert_eq!(blocked.status, "blocked");
    let answer = AnswerRequest::Permission {
        option_id: "allow".into(),
    };
    assert!(matches!(
        f.store.submit_answer(&session, "p", &answer).unwrap(),
        AnswerSubmission::Queued(_)
    ));
    assert_eq!(f.store.answers_to_send("host").unwrap().len(), 1);
    f.store
        .update_ticket(
            &f.hat,
            &blocked.id,
            "operator",
            &UpdateTicket {
                expected_version: blocked.version,
                request_key: "pause".into(),
                status: Some("paused".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let reopened = Store::open(&f.dir.path().join("hennery.db")).unwrap();
    assert!(reopened.answers_to_send("host").unwrap().is_empty());
    assert!(
        !reopened
            .deliver_answer_if_current(&session, "p", || panic!("stale approval was sent"))
            .unwrap()
    );
    assert_eq!(
        reopened.submit_answer(&session, "p", &answer).unwrap(),
        AnswerSubmission::NotOpen
    );
}

#[test]
fn older_ticket_reentering_the_queue_follows_work_that_was_already_ready() {
    let f = Fixture::new();
    f.assign();
    let assigned = f.session();
    let other = f
        .store
        .create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(json!({"title":"Other report","project":"alpha","request_key":"other"})).unwrap(),
        )
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    f.store
        .conn()
        .execute("UPDATE sessions SET lifecycle='parked' WHERE id=?1", [assigned])
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    let conn = f.store.conn();
    let first: String = conn
        .query_row(
            "SELECT ticket_id FROM work_ready_positions ORDER BY sequence LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first, other.id);
}

#[test]
fn an_unconfirmed_host_start_has_one_stop_decision_and_never_duplicates_automatically() {
    let f = Fixture::new();
    f.assign();
    let session = f.session();
    f.store
        .conn()
        .execute(
            "UPDATE session_attach_evidence SET launch_sent=1 WHERE session_id=?1",
            [&session],
        )
        .unwrap();
    f.store
        .conn()
        .execute(
            "UPDATE work_attempts SET unreachable_since=unixepoch()-301 WHERE session_id=?1",
            [&session],
        )
        .unwrap();
    f.store.reconcile_work(|_| false).unwrap();
    f.store
        .conn()
        .execute(
            "UPDATE work_attempts SET stopping_since=unixepoch()-181 WHERE session_id=?1",
            [&session],
        )
        .unwrap();
    f.store.reconcile_work(|_| false).unwrap();
    let blocked = f.ticket();
    assert_eq!(blocked.status, "blocked");
    assert_eq!(blocked.next_action, super::STOP_QUESTION);
    f.store.reconcile_work(|_| false).unwrap();
    assert_eq!(f.ticket().version, blocked.version);
    f.assign();
    assert_eq!(f.count(), 1);
}

#[test]
fn first_idle_reconciliation_leaves_the_database_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hennery.db");
    let store = Store::open(&path).unwrap();
    let reader = rusqlite::Connection::open(&path).unwrap();
    let version = || {
        reader
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    store.reconcile_work(|_| false).unwrap();
    assert_eq!(version(), before);
}

#[test]
fn deleting_an_unreachable_worker_keeps_one_fenced_generation() {
    let f = Fixture::new();
    f.assign();
    let session = f.session();
    f.store
        .conn()
        .execute(
            "UPDATE session_attach_evidence SET launch_sent=1 WHERE session_id=?1",
            [&session],
        )
        .unwrap();
    let verdict = f
        .store
        .delete_session(
            &session,
            Some(&crate::store::Unattached {
                lifecycle: "starting".into(),
                presumed_parked: false,
            }),
        )
        .unwrap();
    assert!(matches!(verdict, crate::store::Deletion::Done { .. }));
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "blocked");
    assert_eq!(f.ticket().next_action, super::STOP_QUESTION);
    f.assign();
    assert_eq!(f.count(), 1);
    let detached:bool=f.store.conn().query_row("SELECT session_id IS NULL AND phase='stopping' AND stopping_since<=unixepoch()-180 FROM work_attempts WHERE ticket_id=?1",[&f.ticket.id],|r|r.get(0)).unwrap();
    assert!(detached);
}

#[test]
fn operator_can_reuse_a_recorded_answer_with_version_and_effect_guards() {
    let f = Fixture::new();
    let block = || {
        let t = f.ticket();
        f.store
            .update_ticket(
                &f.hat,
                &t.id,
                "controller",
                &UpdateTicket {
                    request_key: format!("block-{}", t.version),
                    expected_version: t.version,
                    status: Some("blocked".into()),
                    next_action: Some("Which operation?".into()),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    let answer = |req: serde_json::Value| {
        api::answer_ticket(&f.store, &f.hat, &f.ticket.id, serde_json::from_value(req).unwrap())
    };
    block();
    let original =
        answer(json!({"expected_version":f.ticket().version,"answer":"Review only","request_key":"first"})).unwrap();
    block();
    let nudge = answer(json!({"expected_version":f.ticket().version,"answer":".","request_key":"nudge"})).unwrap();
    block();
    let current = f.ticket();
    let req =
        json!({"expected_version":current.version,"previous_answer_version":original.version,"request_key":"reuse"});
    let mut invalid = req.clone();
    invalid["previous_answer_version"] = json!(nudge.version);
    assert!(answer(invalid).is_err());
    let mut stale = req.clone();
    stale["expected_version"] = json!(current.version - 1);
    assert!(answer(stale).is_err());
    f.store.conn().execute("INSERT INTO work_attempts(owner_id,ticket_id,generation,host_id,agent,cwd,phase,budget,effect_pending) VALUES(?1,?2,1,'host','codex','/scratch','stopped',1,1)",params![f.store.owner_id(),current.id]).unwrap();
    assert!(answer(req.clone()).is_err());
    f.store
        .conn()
        .execute("UPDATE work_attempts SET effect_pending=0", [])
        .unwrap();
    let resumed = answer(req.clone()).unwrap();
    assert_eq!(resumed.status, "queued");
    assert_eq!(resumed.authority, original.authority);
    assert!(resumed.next_action.contains("Review only"));
    assert_eq!(answer(req).unwrap().version, resumed.version);
    let history = f.ticket().history;
    assert_eq!(history.iter().filter(|h| h.actor == "operator:answer").count(), 2);
    assert_eq!(history.iter().filter(|h| h.actor == "operator:resume").count(), 1);
}

#[test]
fn project_inventory_includes_runner_only_and_deduplicates_ticket_projects() {
    let f = Fixture::new();
    f.store.conn().execute("INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency) VALUES(?1,?2,'runner-only','host','claude','/runner-only',1,8)", params![f.store.owner_id(), f.hat]).unwrap();
    let mut conn = f.store.conn();
    let tx = conn.transaction().unwrap();
    assert_eq!(
        super::projects_in(&tx, f.store.owner_id(), &f.hat).unwrap(),
        vec!["alpha", "runner-only"]
    );
    assert!(super::projects_in(&tx, "another-owner", &f.hat).unwrap().is_empty());
    assert!(
        super::projects_in(&tx, f.store.owner_id(), "another-hat")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_ticket_suspended_for_a_steward_resumes_once_the_steward_has_finished() {
    let f = Fixture::new();
    let input = serde_json::from_value(json!({"title":"Own the pull request","project":"alpha","request_key":"owner"}))
        .unwrap();
    let primary = f.store.create_ticket(&f.hat, "operator", &input).unwrap();
    f.assign();
    let first = f.session();
    let url = "https://github.com/acme/demo/pull/7";
    for (ticket, owns) in [(&primary.id, 1), (&f.ticket.id, 0)] {
        f.store
            .conn()
            .execute(
                "INSERT INTO native_work_links(owner_id,hat_id,url,ticket_id,owns_object) VALUES(?1,?2,?3,?4,?5)",
                params![f.store.owner_id(), f.hat, url, ticket, owns],
            )
            .unwrap();
    }
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "waiting");
    assert_eq!(f.ticket().next_action, STEWARD_WAIT);
    f.store
        .conn()
        .execute("UPDATE sessions SET lifecycle='closed' WHERE id=?1", [&first])
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    // The live steward keeps the linked ticket observe-only.
    assert_eq!(f.ticket().status, "waiting");
    let primary = f.store.get_ticket(&f.hat, &primary.id).unwrap();
    f.store
        .update_ticket(
            &f.hat,
            &primary.id,
            "operator",
            &UpdateTicket {
                expected_version: primary.version,
                request_key: "cancel-owner".into(),
                status: Some("cancelled".into()),
                next_action: Some("Superseded".into()),
                ..Default::default()
            },
        )
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "queued");
    assert_eq!(f.ticket().next_action, STEWARD_RELEASED);
    f.assign();
    assert_eq!(f.ticket().status, "working");
    assert_eq!(f.count(), 2);
}

#[test]
fn an_observe_only_ticket_resumes_when_its_owning_ticket_finishes() {
    let f = Fixture::new();
    let input = serde_json::from_value(json!({"title":"Own the pull request","project":"alpha","request_key":"owner"}))
        .unwrap();
    let primary = f.store.create_ticket(&f.hat, "operator", &input).unwrap();
    let url = "https://github.com/acme/demo/pull/8";
    for (ticket, owns) in [(&primary.id, 1), (&f.ticket.id, 0)] {
        f.store
            .conn()
            .execute(
                "INSERT INTO native_work_links(owner_id,hat_id,url,ticket_id,owns_object) VALUES(?1,?2,?3,?4,?5)",
                params![f.store.owner_id(), f.hat, url, ticket, owns],
            )
            .unwrap();
    }
    let observing = format!(
        "Observe only. Work ticket {} owns changes to a linked object.",
        primary.id
    );
    let t = f.ticket();
    f.store
        .update_ticket(
            &f.hat,
            &t.id,
            "source-observer",
            &UpdateTicket {
                expected_version: t.version,
                request_key: "observe".into(),
                status: Some("waiting".into()),
                next_action: Some(observing.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "waiting");
    f.store
        .update_ticket(
            &f.hat,
            &primary.id,
            "operator",
            &UpdateTicket {
                expected_version: primary.version,
                request_key: "cancel-owner".into(),
                status: Some("cancelled".into()),
                next_action: Some("Superseded".into()),
                ..Default::default()
            },
        )
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    assert_eq!(f.ticket().status, "queued");
    assert_eq!(f.ticket().next_action, STEWARD_RELEASED);
}

fn instruct(f: &Fixture, key: &str, mode: &str, text: &str, start_now: bool) -> Result<Ticket> {
    api::instruct_ticket(
        &f.store,
        &f.hat,
        &f.ticket.id,
        api::Instruction {
            expected_version: f.ticket().version,
            request_key: key.into(),
            mode: mode.into(),
            text: text.into(),
            start_now,
        },
    )
}
fn instructions(f: &Fixture) -> Vec<(String, String)> {
    let mut c = f.store.conn();
    let tx = c.transaction().unwrap();
    f.store
        .operator_instructions_in(&tx, &f.hat, &f.ticket.id)
        .unwrap()
        .into_iter()
        .map(|v| (v["mode"].as_str().unwrap().into(), v["text"].as_str().unwrap().into()))
        .collect()
}

#[test]
fn operator_instructions_append_replace_and_survive_a_retry() {
    let f = Fixture::new();
    f.assign();
    let before = f.ticket();
    instruct(&f, "a1", "append", "Use the staging database", false).unwrap();
    instruct(&f, "a2", "append", "Skip the migration step", false).unwrap();
    assert_eq!(instructions(&f).len(), 2);
    let replaced = instruct(&f, "r1", "replace", "Only write the report", false).unwrap();
    // A retried request returns the recorded result without a second entry.
    let retried = api::instruct_ticket(
        &f.store,
        &f.hat,
        &f.ticket.id,
        api::Instruction {
            expected_version: replaced.version - 1,
            request_key: "r1".into(),
            mode: "replace".into(),
            text: "Only write the report".into(),
            start_now: false,
        },
    )
    .unwrap();
    assert_eq!(retried.version, replaced.version);
    instruct(&f, "a3", "append", "Send it to me first", false).unwrap();
    assert_eq!(
        instructions(&f),
        vec![
            ("replace".into(), "Only write the report".into()),
            ("append".into(), "Send it to me first".into())
        ]
    );
    // The working assignment is untouched; its next report rereads.
    let t = f.ticket();
    assert_eq!(t.status, "working");
    assert_eq!(t.next_action, before.next_action);
    assert_eq!(t.version, before.version + 4);
    assert!(instruct(&f, "bad", "prepend", "x", false).is_err());
}

#[test]
fn an_instruction_can_start_the_next_round_of_a_paused_ticket() {
    let f = Fixture::new();
    let t = f.ticket();
    f.store
        .update_ticket(
            &f.hat,
            &t.id,
            "operator",
            &UpdateTicket {
                expected_version: t.version,
                request_key: "pause".into(),
                status: Some("paused".into()),
                next_action: Some("Hold".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let started = instruct(&f, "go", "append", "Use the new API key from the vault", true).unwrap();
    assert_eq!(started.status, "queued");
    f.assign();
    assert_eq!(f.ticket().status, "working");
    let done = f.ticket();
    f.store
        .update_ticket(
            &f.hat,
            &done.id,
            "operator",
            &UpdateTicket {
                expected_version: done.version,
                request_key: "cancel".into(),
                status: Some("cancelled".into()),
                next_action: Some("Stop".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        instruct(&f, "late", "append", "x", false).unwrap_err().to_string(),
        "ticket_closed"
    );
}

#[test]
fn deleting_a_ticket_requires_no_active_session_children_or_dependents() {
    let f = Fixture::new();
    f.assign();
    let session = f.session();
    let version = f.ticket().version;
    assert_eq!(
        api::delete_ticket(&f.store, &f.hat, &f.ticket.id, version)
            .unwrap_err()
            .to_string(),
        "ticket_active"
    );
    let child = f
        .store
        .create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(
                json!({"title":"Child","project":"alpha","request_key":"child","parent_id":f.ticket.id}),
            )
            .unwrap(),
        )
        .unwrap();
    f.store
        .conn()
        .execute("UPDATE sessions SET lifecycle='closed' WHERE id=?1", [&session])
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    let version = f.ticket().version;
    assert_eq!(
        api::delete_ticket(&f.store, &f.hat, &f.ticket.id, version)
            .unwrap_err()
            .to_string(),
        "ticket_has_children"
    );
    api::delete_ticket(&f.store, &f.hat, &child.id, child.version).unwrap();
    let dependent = f
        .store
        .create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(
                json!({"title":"After","project":"alpha","request_key":"after","dependencies":[f.ticket.id]}),
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(
        api::delete_ticket(&f.store, &f.hat, &f.ticket.id, version)
            .unwrap_err()
            .to_string(),
        "ticket_has_dependents"
    );
    api::delete_ticket(&f.store, &f.hat, &dependent.id, dependent.version).unwrap();
    f.store
        .conn()
        .execute(
            "INSERT INTO native_work_links(owner_id,hat_id,url,ticket_id,owns_object) VALUES(?1,?2,'https://github.com/acme/demo/pull/9',?3,1)",
            params![f.store.owner_id(), f.hat, f.ticket.id],
        )
        .unwrap();
    assert!(api::delete_ticket(&f.store, &f.hat, &f.ticket.id, version - 1).is_err());
    api::delete_ticket(&f.store, &f.hat, &f.ticket.id, version).unwrap();
    assert!(f.store.get_ticket(&f.hat, &f.ticket.id).is_err());
    let c = f.store.conn();
    let remembered: String = c
        .query_row("SELECT url FROM work_deleted_sources", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remembered, "https://github.com/acme/demo/pull/9");
    for table in ["work_ticket_history", "work_attempts", "native_work_links"] {
        let n: i64 = c
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE ticket_id=?1"),
                [&f.ticket.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

#[test]
fn runtime_overrides_survive_legacy_edits_and_fence_superseded_attempts() {
    let f = Fixture::new();
    let owner = f.store.owner_id();
    let change = |revision, overrides: Option<serde_json::Value>, cwd: &str| {
        let mut input = json!({"revision":revision,"host_id":"host","cwd":cwd,
            "agent":"codex","enabled":true,"concurrency":2});
        if let Some(overrides) = overrides {
            input["session_config"] = overrides;
        }
        let mut conn = f.store.conn();
        let tx = conn.transaction().unwrap();
        let saved = api::save_runner_in(&tx, owner, &f.hat, "alpha", serde_json::from_value(input).unwrap())?;
        tx.commit()?;
        Ok::<_, anyhow::Error>(saved)
    };
    let config = json!({"mode":"agent-full-access","model":"test-model",
        "effort":{"axis":"reasoning_effort","value":"high"}});
    assert_eq!(change(1, Some(config.clone()), "/scratch").unwrap().revision, 2);
    let unchanged = change(2, None, "/scratch").unwrap();
    assert_eq!(serde_json::to_value(&unchanged).unwrap()["session_config"], config);
    assert_eq!(
        change(3, None, "/moved").unwrap_err().to_string(),
        "work_runner_config_binding"
    );
    f.assign();
    let target = f.session();
    assert_eq!(f.ticket().status, "working");
    assert!(change(3, Some(json!({})), "/scratch").unwrap().session_config.is_none());
    let mut conn = f.store.conn();
    let tx = conn.transaction().unwrap();
    assert!(f.store.independent_origin_in(&tx, &target, &target).unwrap().is_none());
    let phase: String = tx
        .query_row("SELECT phase FROM work_attempts WHERE session_id=?1", [target], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(phase, "stopping");
}

#[test]
fn external_intake_never_enters_automatic_assignment() {
    for enabled in [false, true] {
        let (_dir, state, identity) = crate::external_fixture::world();
        let store = &state.store;
        let owner = store.owner_id();
        let hat = identity.client.hat_id.clone().unwrap();
        let client = identity.client.client_id.clone();
        store.conn().execute("INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency) VALUES(?1,?2,'lab','host','fake','/project',?3,1)",params![owner,hat,enabled]).unwrap();
        store.conn().execute("INSERT INTO external_work_reads(owner_id,client_id,project_id,client_revision,consent_id,granted_at,intake_id)
          SELECT ?1,?2,id,?3,'read',1,'intake' FROM work_project_ids WHERE owner_id=?1 AND hat_id=?4",params![owner,client,identity.client.revision,hat]).unwrap();
        let invoke = |name, args| crate::external_work::invoke(&state, &identity, name, args).unwrap()["data"].clone();
        let p = &invoke("work_capabilities", json!({}))["projects"][0];
        let tickets: Vec<_> = (0..42)
            .map(|i| json!({"external_key":format!("K{i}"),"title":"Simulate","manual_gate":i==31}))
            .collect();
        let result = invoke(
            "work_import",
            json!({"project_id":p["project_id"],"binding":p["binding"],"capability_id":"intake","expected_runner_revision":1,"request_key":"import","tickets":tickets}),
        );
        let ids = result["outcome"]["ticket_ids"].as_object().unwrap();
        assert_eq!(ids.len(), 42);
        for id in ids.values() {
            store.assign_work(&hat, "lab", id.as_str().unwrap(), "host").unwrap();
        }
        let count: i64 = store
            .conn()
            .query_row("SELECT count(*) FROM work_attempts WHERE owner_id=?1", [owner], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }
}

#[test]
fn enabled_runner_waits_for_both_paused_import_release_and_go() {
    let f = Fixture::new();
    let (gate, child) =
        {
            let mut conn = f.store.conn();
            let tx = conn.transaction().unwrap();
            let gate = f
                .store
                .create_paused_ticket_in(
                    &tx,
                    &f.hat,
                    "test-import",
                    &serde_json::from_value(json!({"request_key":"gate","project":"alpha","title":"Gate"})).unwrap(),
                    true,
                )
                .unwrap();
            let child = f.store.create_paused_ticket_in(&tx, &f.hat, "test-import", &serde_json::from_value(
            json!({"request_key":"child","project":"alpha","title":"Dependent work","dependencies":[gate.id]})
        ).unwrap(),false).unwrap();
            tx.commit().unwrap();
            (gate, child)
        };
    let assign = |ticket: &Ticket| f.store.assign_work(&f.hat, "alpha", &ticket.id, "host").unwrap();
    assign(&gate);
    assign(&child);
    assert_eq!(f.count(), 0);
    f.store
        .update_ticket(
            &f.hat,
            &child.id,
            "operator",
            &UpdateTicket {
                request_key: "resume".into(),
                expected_version: child.version,
                status: Some("queued".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assign(&child);
    assert_eq!(f.count(), 0);
    f.store
        .update_ticket(
            &f.hat,
            &gate.id,
            "operator:go",
            &UpdateTicket {
                request_key: "go".into(),
                expected_version: gate.version,
                status: Some("done".into()),
                result: Some("GO".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assign(&child);
    assert_eq!(f.count(), 1);
    let id: String = f
        .store
        .conn()
        .query_row("SELECT ticket_id FROM work_attempts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(id, child.id);
}

#[test]
fn ordinary_question_requires_the_current_safe_generation_and_live_expiry() {
    let f = Fixture::new();
    f.assign();
    let session = f.session();
    let t = f.ticket();
    let current = f
        .store
        .update_ticket(
            &f.hat,
            &t.id,
            &format!("session:{session}"),
            &UpdateTicket {
                expected_version: t.version,
                request_key: "ask".into(),
                status: Some("blocked".into()),
                next_action: Some("Which existing acceptance check comes first?".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let mut conn = f.store.conn();
    let tx = conn.transaction().unwrap();
    let owner = f.store.owner_id();
    tx.execute(
        "UPDATE work_attempts SET phase='stopped',question=?2 WHERE owner_id=?1 AND session_id=?3",
        params![owner, current.next_action, session],
    )
    .unwrap();
    crate::work_decisions::record_in(&tx, &f.store, &current, &session).unwrap();
    let read = || crate::work_decisions::current_in(&tx, &f.store, &f.hat, "alpha", &current.id);
    let question = serde_json::to_value(read().unwrap().unwrap()).unwrap();
    let payload = json!({
        "ticket_id": current.id, "decision_id": question["decision_id"], "generation": question["generation"],
        "expected_version": current.version, "request_key": "answer", "answer": "Start with the listed smoke check."
    });
    let answer = |payload| {
        crate::work_decisions::answer_in(
            &tx,
            &f.store,
            &f.hat,
            "alpha",
            serde_json::from_value(payload).unwrap(),
            "session:peer",
            "one-consent",
        )
    };

    tx.execute(
        "UPDATE work_attempts SET effect_pending=1 WHERE owner_id=?1 AND session_id=?2",
        params![owner, session],
    )
    .unwrap();
    assert!(read().unwrap().is_none());
    assert_eq!(
        answer(payload.clone()).unwrap_err().to_string(),
        "work_decision_conflict"
    );
    tx.execute(
        "UPDATE work_attempts SET effect_pending=0,runtime_pending='permission' WHERE owner_id=?1 AND session_id=?2",
        params![owner, session],
    )
    .unwrap();
    assert!(read().unwrap().is_none());
    tx.execute(
        "UPDATE work_attempts SET runtime_pending=NULL WHERE owner_id=?1 AND session_id=?2",
        params![owner, session],
    )
    .unwrap();

    tx.execute(
        "UPDATE work_ordinary_questions SET expires_at=unixepoch() WHERE owner_id=?1 AND ticket_id=?2",
        params![owner, current.id],
    )
    .unwrap();
    assert!(read().unwrap().is_none());
    assert_eq!(
        answer(payload.clone()).unwrap_err().to_string(),
        "work_decision_expired"
    );
    tx.execute(
        "UPDATE work_ordinary_questions SET expires_at=unixepoch()+60 WHERE owner_id=?1 AND ticket_id=?2",
        params![owner, current.id],
    )
    .unwrap();
    tx.execute(
        "UPDATE work_runners SET enabled=0 WHERE owner_id=?1 AND hat_id=?2 AND project='alpha'",
        params![owner, f.hat],
    )
    .unwrap();
    let mut stale = payload.clone();
    stale["generation"] = json!(2);
    assert_eq!(answer(stale).unwrap_err().to_string(), "work_decision_conflict");
    let accepted = answer(payload.clone()).unwrap();
    assert_eq!(accepted["execution"], "manual_start_required");
    assert_eq!(accepted["status"], "queued");
    assert_eq!(answer(payload.clone()).unwrap(), accepted);
    let mut changed = payload;
    changed["answer"] = json!("Another answer");
    assert_eq!(answer(changed).unwrap_err().to_string(), "ticket_request_conflict");
    assert!(read().unwrap().is_none());
    tx.commit().unwrap();
    drop(conn);
    f.assign();
    assert_eq!(f.count(), 1);
}

#[test]
fn upgrade_restores_an_existing_ordinary_question_from_attempt_and_history() {
    let f = Fixture::new();
    f.assign();
    let t = f.ticket();
    let session = f.session();
    let question = "Which acceptance check should I do first?";
    let updated = f
        .store
        .update_ticket(
            &f.hat,
            &t.id,
            &format!("session:{session}"),
            &UpdateTicket {
                expected_version: t.version,
                request_key: "ask-before-upgrade".into(),
                status: Some("blocked".into()),
                next_action: Some(question.into()),
                ..Default::default()
            },
        )
        .unwrap();
    {
        let c = f.store.conn();
        c.execute(
            "UPDATE work_attempts SET phase='stopped',question=?2 WHERE owner_id=?1 AND session_id=?3",
            params![f.store.owner_id(), question, session],
        )
        .unwrap();
        c.execute_batch(
            "DROP TABLE work_decision_receipts;
            DROP TABLE work_ordinary_questions;
            ALTER TABLE external_work_reads DROP COLUMN answer_id;
            DELETE FROM schema_versions WHERE component='work_decisions';",
        )
        .unwrap();
    }
    let upgraded = Store::open(&f.dir.path().join("hennery.db")).unwrap();
    let mut conn = upgraded.conn();
    let tx = conn.transaction().unwrap();
    let read = crate::work_decisions::current_in(&tx, &upgraded, &f.hat, "alpha", &t.id).unwrap();
    let read = serde_json::to_value(read.unwrap()).unwrap();
    assert_eq!(read["text"], question);
    assert_eq!(read["version"], updated.version);
    assert_eq!(read["kind"], "ordinary_work_question");
}

fn request_manual(f: &Fixture, ticket: &Ticket, revision: i64, key: &str) -> Result<Ticket> {
    let mut conn = f.store.conn();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let ticket = manual_run::request_in(
        &tx,
        &f.store,
        &f.hat,
        Some("alpha"),
        &ticket.id,
        ticket.version,
        revision,
        key,
        "operator:manual-run",
    )?;
    tx.commit()?;
    Ok(ticket)
}

fn set_autostart(f: &Fixture, enabled: bool) {
    let mut conn = f.store.conn();
    let tx = conn.transaction().unwrap();
    let owner = f.store.owner_id();
    let mut runner = runner_in(&tx, owner, &f.hat, "alpha").unwrap().unwrap();
    runner.enabled = enabled;
    api::save_runner_in(&tx, owner, &f.hat, "alpha", runner).unwrap();
    tx.commit().unwrap();
}

#[test]
fn manual_attempt_uses_project_capacity_and_survives_autostart_toggles_until_stopped() {
    let f = Fixture::new();
    set_autostart(&f, false);
    let sibling = f
        .store
        .create_ticket(
            &f.hat,
            "operator",
            &serde_json::from_value(json!({"title":"Other queued","project":"alpha","request_key":"other"})).unwrap(),
        )
        .unwrap();
    let paused = f
        .store
        .update_ticket(
            &f.hat,
            &f.ticket.id,
            "operator",
            &UpdateTicket {
                expected_version: f.ticket.version,
                request_key: "pause".into(),
                status: Some("paused".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let queued = request_manual(&f, &paused, 2, "launch").unwrap();
    assert_eq!(queued.status, "queued");
    assert_eq!(
        request_manual(&f, &paused, 2, "launch").unwrap().version,
        queued.version
    );
    assert_eq!(
        request_manual(&f, &queued, 2, "new-key").unwrap_err().to_string(),
        "work_manual_pending"
    );
    assert_eq!(
        request_manual(&f, &sibling, 1, "old-config").unwrap_err().to_string(),
        "work_runner_revision"
    );

    // Capacity is shared even with other explicitly authorized requests.
    let other = request_manual(&f, &sibling, 2, "also-launch").unwrap();
    f.assign();
    let session = f.session();
    f.store.assign_work(&f.hat, "alpha", &other.id, "host").unwrap();
    assert_eq!(f.count(), 1);
    set_autostart(&f, true);
    set_autostart(&f, false);
    assert_eq!(f.ticket().status, "working");
    assert!(
        f.store
            .work_answer_allowed_in(&f.store.conn(), &session, "pending")
            .unwrap()
    );
    {
        let c = f.store.conn();
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM work_current_assignments WHERE session_id=?1",
                [&session],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    // Stop removes the worker fence and also prevents a later fresh attempt.
    let stopped = f
        .store
        .update_ticket(
            &f.hat,
            &f.ticket.id,
            "operator",
            &UpdateTicket {
                expected_version: f.ticket().version,
                request_key: "stop".into(),
                status: Some("paused".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(stopped.status, "paused");
    assert!(
        !f.store
            .work_answer_allowed_in(&f.store.conn(), &session, "pending")
            .unwrap()
    );
    f.store.assign_work(&f.hat, "alpha", &other.id, "host").unwrap();
    assert_eq!(f.count(), 1);
    f.store
        .conn()
        .execute("UPDATE sessions SET lifecycle='closed' WHERE id=?1", [&session])
        .unwrap();
    f.store.reconcile_work(|_| true).unwrap();
    f.store.assign_work(&f.hat, "alpha", &other.id, "host").unwrap();
    assert_eq!(f.count(), 2);
    f.assign();
    assert_eq!(f.count(), 2);
}

#[test]
fn manual_authorization_is_invalidated_by_later_ticket_edits_and_never_replayed_as_a_new_attempt() {
    let f = Fixture::new();
    set_autostart(&f, false);
    let queued = request_manual(&f, &f.ticket, 2, "first").unwrap();
    f.store
        .update_ticket(
            &f.hat,
            &queued.id,
            "operator",
            &UpdateTicket {
                expected_version: queued.version,
                request_key: "change".into(),
                next_action: Some("Revised before launch".into()),
                ..Default::default()
            },
        )
        .unwrap();
    f.assign();
    assert_eq!(f.count(), 0);
    assert_eq!(
        request_manual(&f, &f.ticket, 2, "first").unwrap().version,
        queued.version
    );
    f.assign();
    assert_eq!(f.count(), 0);
    request_manual(&f, &f.ticket(), 2, "fresh").unwrap();
    f.assign();
    assert_eq!(f.count(), 1);
}

#[test]
fn changing_the_runner_binding_voids_a_queued_manual_request() {
    let f = Fixture::new();
    set_autostart(&f, false);
    request_manual(&f, &f.ticket, 2, "launch").unwrap();
    {
        let mut conn = f.store.conn();
        let tx = conn.transaction().unwrap();
        let owner = f.store.owner_id();
        let mut runner = runner_in(&tx, owner, &f.hat, "alpha").unwrap().unwrap();
        runner.cwd = "/different-folder".into();
        api::save_runner_in(&tx, owner, &f.hat, "alpha", runner).unwrap();
        tx.commit().unwrap();
    }
    f.assign();
    assert_eq!(f.count(), 0);
    request_manual(&f, &f.ticket(), 3, "reviewed-new-folder").unwrap();
    f.assign();
    assert_eq!(f.count(), 1);
}

#[test]
fn feedback_recheck_survives_restart_and_respects_pause_and_disabled_runner() {
    for mode in ["enabled", "disabled", "paused"] {
        let f = Fixture::new();
        f.store
            .conn()
            .execute(
                "UPDATE work_runners SET session_config=?1",
                [json!({"mode":"agent-full-access","model":"test-model"}).to_string()],
            )
            .unwrap();
        f.assign();
        let t = f.ticket();
        let waiting = f
            .store
            .update_ticket(
                &f.hat,
                &t.id,
                "session:test",
                &UpdateTicket {
                    expected_version: t.version,
                    request_key: "wait".into(),
                    status: Some("waiting".into()),
                    next_action: Some("Verify CI".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let feedback = json!({"reason":"ci","observed_head":"a".repeat(40),"round":2,
            "source":"https://github.com/fake/widget/pull/42","exhausted":false});
        f.store
            .conn()
            .execute(
                "UPDATE work_attempts SET next_check=unixepoch()+600,checkpoint='Build queued',feedback=?1",
                [feedback.to_string()],
            )
            .unwrap();
        f.store.reconcile_work(|_| true).unwrap();
        {
            let mut c = f.store.conn();
            let tx = c.transaction().unwrap();
            let p = projection::page(&tx, f.store.owner_id(), &f.hat, &[&t.id], |_| true).unwrap();
            assert_eq!(p[&t.id].primary_reason, "wait.ci");
        }
        if mode == "paused" {
            f.store
                .update_ticket(
                    &f.hat,
                    &t.id,
                    "operator",
                    &UpdateTicket {
                        expected_version: waiting.version,
                        request_key: "pause".into(),
                        status: Some("paused".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        if mode == "disabled" {
            f.store.conn().execute("UPDATE work_runners SET enabled=0", []).unwrap();
        }
        f.store
            .conn()
            .execute("UPDATE work_attempts SET next_check=unixepoch()-1", [])
            .unwrap();
        let reopened = Store::open(&f.dir.path().join("hennery.db")).unwrap();
        for _ in 0..2 {
            reopened.reconcile_work(|_| true).unwrap();
            reopened.assign_work(&f.hat, "alpha", &t.id, "host").unwrap();
        }
        let current = f.ticket();
        if mode == "enabled" {
            assert_eq!(current.status, "working");
            assert!(current.next_action.contains("live PR head"));
            assert_eq!(f.count(), 2);
            let config: String = f
                .store
                .conn()
                .query_row(
                    "SELECT launch_config FROM work_attempts WHERE generation=2",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&config).unwrap()["mode"],
                "agent-full-access"
            );
            let mut c = f.store.conn();
            let tx = c.transaction().unwrap();
            let attempts = runner_session::attempts_in(&tx, f.store.owner_id(), &t.id, i64::MAX, 8).unwrap();
            assert_eq!(attempts[1].feedback.as_ref(), Some(&feedback));
            assert_eq!(attempts[1].checkpoint, "Build queued");
        } else {
            assert_eq!(current.status, if mode == "paused" { "paused" } else { "queued" });
            assert_eq!(f.count(), 1);
        }
    }
}

#[test]
fn outcome_budget_survives_reason_changes_restarts_and_operator_one_shots() {
    let f = Fixture::new();
    for generation in 1..=OUTCOME_LIMIT + 1 {
        if generation > OUTCOME_LIMIT {
            f.assign();
            assert_eq!(f.ticket().status, "paused");
            assert_eq!(f.count(), OUTCOME_LIMIT);
            {
                let mut conn = f.store.conn();
                let tx = conn.transaction().unwrap();
                let p = projection::page(&tx, f.store.owner_id(), &f.hat, &[&f.ticket.id], |_| true).unwrap();
                assert_eq!(p[&f.ticket.id].primary_reason, "budget.exhausted");
                let t = f.ticket.clone();
                let current = f.store.get_ticket_in(&tx, &f.hat, &t.id).unwrap();
                manual_run::request_in(
                    &tx,
                    &f.store,
                    &f.hat,
                    Some("alpha"),
                    &t.id,
                    current.version,
                    1,
                    "external",
                    "external:test:op",
                )
                .unwrap();
                let error = f.store.assign_work_in(&tx, &f.hat, "alpha", &t.id, "host").unwrap_err();
                assert_eq!(error.to_string(), "work_outcome_budget");
            }
            request_manual(&f, &f.ticket(), 1, "one-more").unwrap();
        }
        f.assign();
        let t = f.ticket();
        assert_eq!(t.status, "working");
        let reason = if generation % 2 == 0 {
            "network"
        } else {
            "provider_limit"
        };
        f.store
            .update_ticket(
                &f.hat,
                &t.id,
                "session:test",
                &UpdateTicket {
                    expected_version: t.version,
                    request_key: format!("wait-{generation}"),
                    status: Some("waiting".into()),
                    next_action: Some(reason.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        f.store
            .conn()
            .execute(
                "UPDATE work_attempts SET next_check=unixepoch()-1,feedback=?1 WHERE generation=?2",
                params![json!({"reason":reason,"round":1}).to_string(), generation],
            )
            .unwrap();
        let reopened = Store::open(&f.dir.path().join("hennery.db")).unwrap();
        reopened.reconcile_work(|_| true).unwrap();
        assert_eq!(f.ticket().status, "queued");
    }
    f.assign();
    assert_eq!(f.ticket().status, "paused");
    assert_eq!(f.count(), OUTCOME_LIMIT + 1);
}

mod autopilot_admission {
    use super::*;
    fn enroll(f: &Fixture, p: &str, host: &str, cwd: &str, simulator: bool) -> Ticket {
        let o = f.store.owner_id();
        let mut c = f.store.conn();
        let tx = c.transaction().unwrap();
        tx.execute(
            "INSERT OR IGNORE INTO hosts(id,owner_id,name,public_key,platform,host_version,default_hat_id,created_at)
            VALUES(?1,?2,?1,?1,'linux','test',?3,0)",
            params![host, o, f.hat],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency)
            VALUES(?1,?2,?3,?4,'codex',?5,1,2)",
            params![o, f.hat, p, host, cwd],
        )
        .unwrap();
        let mut input: crate::tickets::CreateTicket =
            serde_json::from_value(json!({"title":p,"request_key":p,"project":p,
            "criteria":[{"text":"Proof"}]}))
            .unwrap();
        input.plan_resources = vec![if simulator { "simulator" } else { "offline" }.into()];
        let t = f
            .store
            .create_paused_ticket_in(&tx, &f.hat, "operator", &input, false)
            .unwrap();
        tx.execute("INSERT INTO work_plan_reviews(owner_id,hat_id,project_id,principal,id,digest,expires,receipt,revision)
            SELECT ?1,?2,id,'test',?3,'digest',0,'{}',1 FROM work_project_ids WHERE owner_id=?1 AND hat_id=?2 AND project=?3",params![o,f.hat,p]).unwrap();
        tx.execute("INSERT INTO work_pilot_runs(owner_id,hat_id,project_id,project,id,revision,policy,principal,request_key,digest,starts,expires,budget)
            SELECT ?1,?2,project_id,?3,?3,1,policy,'test',?3,'digest',unixepoch(),unixepoch()+600,5 FROM work_pilot_policy
            WHERE owner_id=?1 AND hat_id=?2 AND project=?3",params![o,f.hat,p]).unwrap();
        tx.execute(
            "INSERT INTO work_pilot_members VALUES(?1,?2,?3,?2,1,?4)",
            params![o, p, t.id, simulator],
        )
        .unwrap();
        tx.commit().unwrap();
        t
    }
    fn claim(store: &Store, t: &Ticket, host: &str) {
        store.assign_work(&t.hat_id, &t.project, &t.id, host).unwrap();
    }
    #[test]
    fn concurrent_collectors_share_slots_and_restart_preserves_the_claim() {
        let f = Fixture::new();
        let a = enroll(&f, "A", "host", "/a", true);
        let b = enroll(&f, "B", "host", "/b", true);
        let path = f.dir.path().join("hennery.db");
        let other = Store::open(&path).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            s.spawn(|| {
                barrier.wait();
                claim(&f.store, &a, "host")
            });
            barrier.wait();
            claim(&other, &b, "host")
        });
        assert_eq!(f.count(), 1);
        let first = f.session();
        drop(other);
        let reopened = Store::open(&path).unwrap();
        reopened.reconcile_work(|_| false).unwrap();
        for t in [&a, &b] {
            claim(&reopened, t, "host");
        }
        assert_eq!(f.count(), 1);
        assert_eq!(f.session(), first);
        let winner: String = reopened
            .conn()
            .query_row("SELECT ticket_id FROM work_attempts", [], |r| r.get(0))
            .unwrap();
        let loser = if winner == a.id { b } else { a };
        assert_eq!(reopened.get_ticket(&loser.hat_id, &loser.id).unwrap().version, 1);
        // A redacted, unconfirmed stop still owns the original simulator.
        reopened
            .conn()
            .execute(
                "UPDATE work_attempts SET phase='stopping',host_id='',cwd='',session_id=NULL",
                [],
            )
            .unwrap();
        claim(&reopened, &loser, "host");
        assert_eq!(f.count(), 1);
        reopened
            .conn()
            .execute("UPDATE work_attempts SET phase='stopped'", [])
            .unwrap();
        claim(&reopened, &loser, "host");
        assert_eq!(f.count(), 2);
    }

    #[test]
    fn host_global_and_overlapping_checkout_caps_include_in_flight_work() {
        let f = Fixture::new();
        for (p, host, cwd, expected) in [
            ("A", "host", "/a", 1),
            ("nested", "host", "/a/sub", 1),
            ("B", "host", "/b", 2),
            ("C", "host", "/c", 2),
            ("D", "other", "/a", 3),
            ("E", "other", "/e", 4),
            ("F", "third", "/f", 4),
        ] {
            let t = enroll(&f, p, host, cwd, false);
            claim(&f.store, &t, host);
            assert_eq!(f.count(), expected, "{p}");
        }
        f.assign();
        assert_eq!(f.count(), 4);
    }

    #[test]
    fn admission_is_rechecked_before_prompt_and_answer_and_cannot_recover_into_the_queue() {
        for invalidate in [
            "UPDATE work_pilot_runs SET expires=unixepoch()-1",
            "UPDATE work_pilot_runs SET stopped='operator'",
            "UPDATE work_runners SET enabled=0,revision=revision+1",
            "UPDATE work_runners SET revision=revision+1",
            "UPDATE work_project_ids SET binding='different'",
            "UPDATE hosts SET revoked_at=unixepoch()",
            "INSERT INTO native_work_links(owner_id,hat_id,url,ticket_id,owns_object) SELECT owner_id,hat_id,'https://github.com/acme/demo/pull/9',id,1 FROM work_tickets WHERE project='test'",
            "UPDATE work_plan_reviews SET revision=2",
        ] {
            let f = Fixture::new();
            let t = enroll(&f, "test", "host", "/test", false);
            claim(&f.store, &t, "host");
            let session = f.session();
            {
                let mut c = f.store.conn();
                let tx = c.transaction().unwrap();
                assert!(
                    f.store
                        .independent_origin_in(&tx, &session, &session)
                        .unwrap()
                        .is_some()
                );
                tx.execute(invalidate, []).unwrap();
                assert!(
                    f.store
                        .independent_origin_in(&tx, &session, &session)
                        .unwrap()
                        .is_none(),
                    "{invalidate}"
                );
                assert!(!f.store.work_answer_allowed_in(&tx, &session, "p").unwrap());
                tx.commit().unwrap();
            }
            f.store.reconcile_work(|_| true).unwrap();
            claim(&f.store, &t, "host");
            assert_eq!(f.count(), 1);
            assert_eq!(f.store.get_ticket(&f.hat, &t.id).unwrap().status, "paused");
        }
    }

    #[test]
    fn an_operator_pause_cancels_the_run_without_blocking_a_later_manual_start() {
        let f = Fixture::new();
        let t = enroll(&f, "A", "host", "/plan", false);
        claim(&f.store, &t, "host");
        let working = f.store.get_ticket(&f.hat, &t.id).unwrap();
        let paused = f
            .store
            .update_ticket(
                &f.hat,
                &t.id,
                "operator",
                &UpdateTicket {
                    expected_version: working.version,
                    request_key: "pause".into(),
                    status: Some("paused".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        f.store.reconcile_work(|_| true).unwrap();
        claim(&f.store, &t, "host");
        assert_eq!(f.count(), 1);
        let mut c = f.store.conn();
        let tx = c.transaction().unwrap();
        assert_eq!(
            tx.query_row("SELECT stopped FROM work_pilot_runs", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ticket_changed"
        );
        assert!(
            manual_run::request_in(
                &tx,
                &f.store,
                &f.hat,
                None,
                &t.id,
                paused.version,
                1,
                "external",
                "external:client"
            )
            .is_err()
        );
        manual_run::request_in(
            &tx,
            &f.store,
            &f.hat,
            None,
            &t.id,
            paused.version,
            1,
            "operator",
            "operator:manual-run",
        )
        .unwrap();
        tx.commit().unwrap();
        drop(c);
        claim(&f.store, &t, "host");
        assert_eq!(f.count(), 2);
    }
}
