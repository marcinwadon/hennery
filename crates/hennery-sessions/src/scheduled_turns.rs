//! Turns a session schedules for itself (spec 2026-12-29). What waits is kept
//! here, apart from the dispatch queue, whose delayed head would hold every
//! message behind it. The worker moves an entry there once it is due and can
//! start; from then on it is an ordinary queue row with a scheduled origin.
//! The text is the agent's: it never gains operator authority.

use crate::{AppState, delegation::SessionToolContext, hub::Hub, store::Store};
use anyhow::{Context, Result, ensure};
use hennery_gateway::identity::SessionIdentity;
use hennery_proto::{plugin::InputOrigin, rest::ScheduledTurn};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// The schema component (`schema_versions.component`): its own, so that a
/// release that does not know it still opens the database.
pub const COMPONENT: &str = "scheduled_turns";

/// `due_at` and `created_at` are Unix milliseconds. The triggers end what a
/// session scheduled with the session itself or its hat, and mark the queue
/// dirty, which announces the change (`Store::flush_prompt_queue_changes`).
pub const MIGRATIONS: &[&str] = &["
    CREATE TABLE hat_scheduled_turns (
        owner_id TEXT NOT NULL,
        hat_id TEXT NOT NULL,
        PRIMARY KEY (owner_id, hat_id),
        FOREIGN KEY (hat_id, owner_id) REFERENCES hats(id, owner_id) ON DELETE CASCADE);
    CREATE TABLE scheduled_turns (
        owner_id TEXT NOT NULL,
        id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        due_at INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        text TEXT NOT NULL,
        edited INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (owner_id, id),
        FOREIGN KEY (session_id, owner_id) REFERENCES sessions(id, owner_id) ON DELETE CASCADE);
    CREATE INDEX scheduled_turns_session ON scheduled_turns(owner_id, session_id, due_at);
    CREATE INDEX scheduled_turns_due ON scheduled_turns(owner_id, due_at);
    CREATE TRIGGER scheduled_turn_insert AFTER INSERT ON scheduled_turns
    BEGIN UPDATE sessions SET prompt_queue_dirty=1 WHERE owner_id=NEW.owner_id AND id=NEW.session_id; END;
    CREATE TRIGGER scheduled_turn_update AFTER UPDATE ON scheduled_turns
    BEGIN UPDATE sessions SET prompt_queue_dirty=1 WHERE owner_id=NEW.owner_id AND id=NEW.session_id; END;
    CREATE TRIGGER scheduled_turn_delete AFTER DELETE ON scheduled_turns
    BEGIN UPDATE sessions SET prompt_queue_dirty=1
        WHERE owner_id=OLD.owner_id AND id=OLD.session_id AND lifecycle<>'deleted'; END;
    CREATE TRIGGER scheduled_turn_session_end AFTER UPDATE OF close_requested, lifecycle, hat_id ON sessions
    WHEN NEW.close_requested=1 OR NEW.lifecycle IN ('closed','archived','deleted') OR NEW.hat_id<>OLD.hat_id
    BEGIN DELETE FROM scheduled_turns WHERE owner_id=NEW.owner_id AND session_id=NEW.id; END;
"];

pub const MAX_PER_SESSION: i64 = 5;
pub const MIN_AHEAD_MS: i64 = 60 * 1000;
pub const MAX_AHEAD_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const MAX_TEXT_BYTES: usize = 16 * 1024;
/// What an exact time may lose between the agent's clock and this one.
const CLOCK_SLACK_MS: i64 = 5 * 1000;

/// `s` may take what its hat's switch permits.
const HAT_ALLOWS: &str = "EXISTS(SELECT 1 FROM hat_scheduled_turns a WHERE a.owner_id=s.owner_id AND a.hat_id=s.hat_id)
    AND NOT EXISTS(SELECT 1 FROM purged_hats p WHERE p.owner_id=s.owner_id AND p.hat_id=s.hat_id)";
/// `s` can start a turn at once, or be resumed for one.
const CAN_START: &str = "s.lifecycle IN ('active','parked') AND s.close_requested=0 AND s.presumed_parked=0
    AND s.configuration_error IS NULL AND s.prompt_queue_held=0 AND s.open_turn_id IS NULL
    AND COALESCE(s.activity,'idle') NOT IN ('blocked','running')
    AND NOT EXISTS(SELECT 1 FROM hosts h WHERE h.owner_id=s.owner_id AND h.id=s.host_id AND h.revoked_at IS NOT NULL)
    AND NOT EXISTS(SELECT 1 FROM pending p WHERE p.owner_id=s.owner_id AND p.session_id=s.id AND p.state='open')
    AND NOT EXISTS(SELECT 1 FROM session_dispatch_queue q WHERE q.owner_id=s.owner_id AND q.target_id=s.id
        AND q.state IN ('queued','waiting_config','awaiting_reconciliation','steering'))";

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |at| i64::try_from(at.as_millis()).unwrap_or(i64::MAX))
}

fn checked_text(text: &str) -> Result<&str> {
    let text = text.trim();
    ensure!(!text.is_empty(), "empty_prompt");
    ensure!(text.len() <= MAX_TEXT_BYTES && !text.contains('\0'), "schedule_text");
    Ok(text)
}

/// When the session's next scheduled turn is due, for its row in the list.
/// None while the operator holds the session: then it waits for them.
pub(crate) fn next_in(conn: &Connection, owner: &str, session: &str) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MIN(t.due_at) FROM scheduled_turns t JOIN sessions s ON s.owner_id=t.owner_id AND s.id=t.session_id
         WHERE t.owner_id=?1 AND t.session_id=?2 AND s.prompt_queue_held=0",
        params![owner, session],
        |r| r.get(0),
    )?)
}

/// Whether the hat of `session` still lets it run what it scheduled.
pub(crate) fn allowed_in(conn: &Connection, owner: &str, session: &str) -> Result<bool> {
    Ok(conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.owner_id=?1 AND s.id=?2 AND {HAT_ALLOWS})"),
        params![owner, session],
        |r| r.get(0),
    )?)
}

/// What waits in a session, the nearest first.
fn waiting_in(conn: &Connection, owner: &str, session: &str) -> Result<Vec<ScheduledTurn>> {
    // The scheduled turns that ran since somebody last wrote to the session.
    let ran: u32 = conn.query_row(
        "SELECT COUNT(*) FROM events e WHERE e.owner_id=?1 AND e.session_id=?2 AND e.kind='user_turn' AND e.applied=1
         AND json_extract(e.body,'$.origin.kind')='scheduled'
         AND EXISTS(SELECT 1 FROM scheduled_turns t WHERE t.owner_id=?1 AND t.session_id=?2)
         AND e.event_id>(SELECT COALESCE(MAX(o.event_id),0) FROM events o WHERE o.owner_id=?1 AND o.session_id=?2
             AND o.kind IN ('user_turn','user_steering') AND o.applied=1
             AND COALESCE(json_extract(o.body,'$.origin.kind'),'operator') IN ('operator','external_client'))",
        params![owner, session],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT id,due_at,created_at,text,edited FROM scheduled_turns WHERE owner_id=?1 AND session_id=?2
         ORDER BY due_at,id",
    )?;
    let mut in_a_row = ran;
    Ok(stmt
        .query_map(params![owner, session], |r| {
            in_a_row += 1;
            Ok(ScheduledTurn {
                id: r.get(0)?,
                at: r.get(1)?,
                created_at: r.get(2)?,
                text: r.get(3)?,
                edited: r.get(4)?,
                in_a_row,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

impl Store {
    /// The hat's switch, off without a row. Off ends what waits in the hat,
    /// also what the host does not have yet.
    pub fn hat_scheduled_turns(&self, hat: &str, change: Option<bool>) -> Result<Option<bool>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: Option<bool> = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM hat_scheduled_turns WHERE owner_id=?1 AND hat_id=?2)
                 FROM hats WHERE owner_id=?1 AND id=?2 AND NOT EXISTS(
                     SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2)",
                params![self.owner_id(), hat],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else { return Ok(None) };
        match change {
            Some(true) => {
                tx.execute(
                    "INSERT OR IGNORE INTO hat_scheduled_turns(owner_id,hat_id) VALUES (?1,?2)",
                    params![self.owner_id(), hat],
                )?;
            }
            Some(false) => {
                tx.execute(
                    "DELETE FROM hat_scheduled_turns WHERE owner_id=?1 AND hat_id=?2",
                    params![self.owner_id(), hat],
                )?;
                tx.execute(
                    "DELETE FROM scheduled_turns WHERE owner_id=?1
                     AND session_id IN (SELECT id FROM sessions WHERE owner_id=?1 AND hat_id=?2)",
                    params![self.owner_id(), hat],
                )?;
                let released = {
                    let mut stmt = tx.prepare(
                        "SELECT q.operation_id FROM session_dispatch_queue q
                         JOIN sessions s ON s.owner_id=q.owner_id AND s.id=q.target_id
                         WHERE q.owner_id=?1 AND s.hat_id=?2 AND q.origin='operator'
                         AND q.state IN ('queued','waiting_config') AND json_extract(q.input_origin,'$.kind')='scheduled'",
                    )?;
                    stmt.query_map(params![self.owner_id(), hat], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                for id in released {
                    tx.execute(
                        "DELETE FROM session_dispatch_queue WHERE owner_id=?1 AND operation_id=?2",
                        params![self.owner_id(), id],
                    )?;
                    tx.execute(
                        "DELETE FROM session_operations WHERE owner_id=?1 AND operation_id=?2 AND tool='operator_prompt'",
                        params![self.owner_id(), id],
                    )?;
                }
            }
            None => {}
        }
        tx.commit()?;
        Ok(Some(change.unwrap_or(current)))
    }

    /// An ordinary session of a hat that permits it. A delegated child's or a
    /// Work attempt's turns are reported to somebody, who did not ask for more.
    pub fn may_schedule_turns(&self, session: &str) -> Result<bool> {
        self.may_schedule_in(&self.conn(), session)
    }

    fn may_schedule_in(&self, conn: &Connection, session: &str) -> Result<bool> {
        Ok(conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.owner_id=?1 AND s.id=?2 AND s.delegated_child=0
                 AND NOT EXISTS(SELECT 1 FROM work_attempts w WHERE w.owner_id=s.owner_id AND w.session_id=s.id)
                 AND {HAT_ALLOWS})"
            ),
            params![self.owner_id(), session],
            |r| r.get(0),
        )?)
    }

    fn schedule_turn_in(&self, tx: &Transaction<'_>, session: &str, text: &str, at: i64, now: i64) -> Result<String> {
        let text = checked_text(text)?;
        ensure!(self.may_schedule_in(tx, session)?, "scheduling_disabled");
        ensure!(
            at >= now + MIN_AHEAD_MS - CLOCK_SLACK_MS && at <= now + MAX_AHEAD_MS + CLOCK_SLACK_MS,
            "schedule_time"
        );
        // A call the agent repeats after an answer it did not get.
        let same: Option<String> = tx
            .query_row(
                "SELECT id FROM scheduled_turns WHERE owner_id=?1 AND session_id=?2 AND text=?3
                 AND ABS(due_at-?4)<=?5 AND ?6-created_at<=60000",
                params![self.owner_id(), session, text, at, 2 * CLOCK_SLACK_MS, now],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = same {
            return Ok(id);
        }
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM scheduled_turns WHERE owner_id=?1 AND session_id=?2",
            params![self.owner_id(), session],
            |r| r.get(0),
        )?;
        ensure!(count < MAX_PER_SESSION, "schedule_limit");
        let id = uuid::Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO scheduled_turns(owner_id,id,session_id,due_at,created_at,text) VALUES (?1,?2,?3,?4,?5,?6)",
            params![self.owner_id(), id, session, at, now, text],
        )?;
        Ok(id)
    }

    pub fn schedule_turn(&self, session: &str, text: &str, at: i64, now: i64) -> Result<String> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = self.schedule_turn_in(&tx, session, text, at, now)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn scheduled_turns(&self, session: &str) -> Result<Vec<ScheduledTurn>> {
        waiting_in(&self.conn(), self.owner_id(), session)
    }

    /// The operator's change of what the agent wrote. It stays the agent's
    /// turn: the origin says who scheduled it, not who typed last.
    pub fn edit_scheduled_turn(&self, session: &str, id: &str, at: i64, text: &str, now: i64) -> Result<()> {
        let text = checked_text(text)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let due: Option<i64> = tx
            .query_row(
                "SELECT due_at FROM scheduled_turns WHERE owner_id=?1 AND session_id=?2 AND id=?3",
                params![self.owner_id(), session, id],
                |r| r.get(0),
            )
            .optional()?;
        let due = due.context("scheduled_turn_gone")?;
        // An unchanged time may be past already: the turn waits to start.
        ensure!(
            at == due || (at > now && at <= now + MAX_AHEAD_MS + CLOCK_SLACK_MS),
            "schedule_time"
        );
        tx.execute(
            "UPDATE scheduled_turns SET edited=(edited OR text<>?5),due_at=?4,text=?5
             WHERE owner_id=?1 AND session_id=?2 AND id=?3",
            params![self.owner_id(), session, id, at, text],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// "Run now": due at once. Like a new message of the operator's, it ends
    /// the hold of a session they parked.
    pub fn run_scheduled_turn(&self, session: &str, id: &str, now: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE scheduled_turns SET due_at=MIN(due_at,?4) WHERE owner_id=?1 AND session_id=?2 AND id=?3",
            params![self.owner_id(), session, id, now],
        )?;
        ensure!(changed == 1, "scheduled_turn_gone");
        tx.execute(
            "UPDATE sessions SET prompt_queue_held=CASE WHEN lifecycle='active' AND prompt_queue_held<>0 THEN 2 ELSE 0 END
             WHERE owner_id=?1 AND id=?2",
            params![self.owner_id(), session],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn cancel_scheduled_turn(&self, session: &str, id: &str) -> Result<()> {
        let changed = self.conn().execute(
            "DELETE FROM scheduled_turns WHERE owner_id=?1 AND session_id=?2 AND id=?3",
            params![self.owner_id(), session, id],
        )?;
        ensure!(changed == 1, "scheduled_turn_gone");
        Ok(())
    }

    /// Move what is due into the dispatch queue, one entry of a session at a
    /// time, and only where it can start now: a busy session, one parked by
    /// hand and one whose host is away keep theirs until they can.
    pub fn release_scheduled_turns(&self, hub: &Hub, now: i64) -> Result<()> {
        let mut conn = self.conn();
        let any: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduled_turns WHERE owner_id=?1 AND due_at<=?2)",
            params![self.owner_id(), now],
            |r| r.get(0),
        )?;
        if !any {
            return Ok(());
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let due = {
            let mut stmt = tx.prepare(&format!(
                "SELECT t.id,t.session_id,t.text,s.host_id FROM scheduled_turns t
                 JOIN sessions s ON s.owner_id=t.owner_id AND s.id=t.session_id
                 WHERE t.owner_id=?1 AND t.due_at<=?2 AND {HAT_ALLOWS} AND {CAN_START}
                 AND NOT EXISTS(SELECT 1 FROM scheduled_turns o WHERE o.owner_id=t.owner_id
                     AND o.session_id=t.session_id AND (o.due_at,o.id)<(t.due_at,t.id))
                 ORDER BY t.due_at,t.id"
            ))?;
            stmt.query_map(params![self.owner_id(), now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, session, text, host) in due {
            if !hub.is_ready(&host) {
                continue;
            }
            let prompt = crate::content::check(vec![json!({"type":"text","text":text})])
                .map_err(|_| anyhow::anyhow!("invalid scheduled turn"))?;
            // Refused before anything is written: the entry stays.
            let queued = match self.insert_followup_in(&tx, &session, &prompt, None) {
                Ok(queued) => queued,
                Err(err) => {
                    tracing::debug!(session_id = session, error = %err, "scheduled turn deferred");
                    continue;
                }
            };
            self.set_scheduled_origin_in(
                &tx,
                &queued,
                &InputOrigin::Scheduled {
                    schedule_id: id.clone(),
                },
            )?;
            tx.execute(
                "DELETE FROM scheduled_turns WHERE owner_id=?1 AND id=?2",
                params![self.owner_id(), id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn set_scheduled_origin_in(
        &self,
        tx: &Transaction<'_>,
        operation: &str,
        origin: &InputOrigin,
    ) -> Result<()> {
        tx.execute(
            "UPDATE session_dispatch_queue SET input_origin=?3 WHERE owner_id=?1 AND operation_id=?2",
            params![self.owner_id(), operation, serde_json::to_string(origin)?],
        )?;
        Ok(())
    }
}

pub fn tools(enabled: bool) -> Value {
    if !enabled {
        return json!({"tools": []});
    }
    json!({"tools": [{
        "name": "session_schedule_turn",
        "description": "Queue one later turn in this session, with a prompt you write to yourself. Use it instead of waiting or polling inside a turn, for example to look at a pull request again in 15 minutes. It runs once: to repeat, schedule the next one from that turn, and stop scheduling when the condition is met. Make the prompt self-contained: what to check, what to do when it is ready, and whether to schedule another look. End your turn after scheduling. Give in_minutes, or at with a UTC offset; from 1 minute to 30 days ahead, at most 5 waiting. The operator sees it and can edit, run or cancel it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "minLength": 1, "maxLength": MAX_TEXT_BYTES},
                "in_minutes": {"type": "integer", "minimum": 1, "maximum": 43200},
                "at": {"type": "string", "description": "RFC 3339 time with an offset, such as 2027-01-15T18:45:00+01:00. Give this or in_minutes, not both."}
            },
            "required": ["prompt"], "additionalProperties": false
        }
    }, {
        "name": "session_scheduled_turns",
        "description": "List the turns that wait in this session, the nearest first, with the time now.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
    }, {
        "name": "session_cancel_scheduled_turn",
        "description": "Cancel a waiting turn of this session by its id.",
        "inputSchema": {
            "type": "object", "properties": {"id": {"type": "string", "minLength": 1, "maxLength": 128}},
            "required": ["id"], "additionalProperties": false
        }
    }]})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleArgs {
    prompt: String,
    in_minutes: Option<i64>,
    at: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    id: String,
}

fn stamp(ms: i64) -> Result<String> {
    Ok(OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000))?.format(&Rfc3339)?)
}

fn listed(turns: &[ScheduledTurn], now: i64) -> Result<Value> {
    let turns = turns
        .iter()
        .map(|turn| {
            Ok(json!({
                "id": turn.id, "at": stamp(turn.at)?, "prompt": turn.text,
                "scheduled_in_a_row": turn.in_a_row, "edited_by_operator": turn.edited,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"now": stamp(now)?, "scheduled_turns": turns}))
}

pub fn execute(state: &AppState, identity: &SessionIdentity, name: &str, args: Value) -> Result<Value> {
    let now = now_ms();
    let result = {
        let store = &state.store;
        let mut conn = store.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let caller: SessionToolContext = store
            .file_tool_context_in(&tx, identity, true)?
            .context("session_starting")?;
        let session = caller.session_id();
        ensure!(store.may_schedule_in(&tx, session)?, "scheduling_disabled");
        match name {
            "session_schedule_turn" => {
                let args: ScheduleArgs = serde_json::from_value(args)?;
                let at = match (args.in_minutes, args.at) {
                    (Some(minutes), None) => minutes
                        .checked_mul(60_000)
                        .and_then(|ahead| now.checked_add(ahead))
                        .context("schedule_time")?,
                    (None, Some(at)) => {
                        OffsetDateTime::parse(&at, &Rfc3339)
                            .map_err(|_| anyhow::anyhow!("schedule_time_format"))?
                            .unix_timestamp()
                            * 1000
                    }
                    _ => anyhow::bail!("schedule_time_format"),
                };
                store.schedule_turn_in(&tx, session, &args.prompt, at, now)?;
            }
            "session_scheduled_turns" => {
                let NoArgs {} = serde_json::from_value(args)?;
            }
            "session_cancel_scheduled_turn" => {
                let args: CancelArgs = serde_json::from_value(args)?;
                let changed = tx.execute(
                    "DELETE FROM scheduled_turns WHERE owner_id=?1 AND session_id=?2 AND id=?3",
                    params![store.owner_id(), session, args.id],
                )?;
                ensure!(changed == 1, "scheduled_turn_gone");
            }
            _ => anyhow::bail!("invalid_arguments"),
        }
        let result = listed(&waiting_in(&tx, store.owner_id(), session)?, now)?;
        tx.commit()?;
        result
    };
    // The change is committed; the worker repairs a missed announcement.
    if let Err(err) = state.store.flush_prompt_queue_changes(&state.hub) {
        tracing::warn!(error = %err, "scheduled turn notification deferred");
    }
    Ok(result)
}
