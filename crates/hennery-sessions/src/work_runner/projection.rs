//! One page of durable facts and a sampled connection state. No scheduler writes.
use anyhow::Result;
use rusqlite::{Transaction, params};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Clone, Debug, Serialize)]
pub struct Projection {
    pub external_key: Option<String>,
    pub task_state: &'static str,
    pub execution_state: &'static str,
    pub primary_reason: &'static str,
    pub label: &'static str,
    pub generation: Option<i64>,
    pub outcome_limit: i64,
    pub phase: Option<String>,
    pub next_check: Option<i64>,
    pub runner_revision: Option<i64>,
    pub host_ready: Option<bool>,
    pub manual: bool,
    pub launch_confirmed: Option<bool>,
    pub ticket_version: i64,
    pub last_progress_at: Option<i64>,
    pub worker_question: bool,
    pub as_of: i64,
}

#[derive(Default)]
struct Facts {
    status: String,
    gate: bool,
    blocked: bool,
    enabled: Option<bool>,
    host: Option<bool>,
    full: bool,
    phase: Option<String>,
    manual: bool,
    pending: bool,
    answered: bool,
    uncertain: bool,
    failed: bool,
    retry: bool,
    verify_stop: bool,
    wait_reason: Option<String>,
}

impl Facts {
    fn classify(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        let active = matches!(self.phase.as_deref(), Some("reserved" | "starting" | "running"));
        let last = if self.failed {
            "failed"
        } else if self.phase.is_some() {
            "stopped"
        } else {
            "idle"
        };
        let task = match self.status.as_str() {
            "done" => "done",
            "cancelled" => "cancelled",
            "paused" => "paused",
            "blocked" => "blocked",
            _ if self.blocked => "blocked",
            "queued" if !self.manual && !active => "ready",
            _ => "accepted",
        };
        let (state, code, label) = match self.status.as_str() {
            _ if self.uncertain && !active => ("waiting", "effect.uncertain", "Verify the previous external action"),
            _ if self.verify_stop => ("stopping", "stop.verify", "Verify that the previous session stopped"),
            _ if self.phase.as_deref() == Some("stopping") => {
                ("stopping", "stop.pending", "Waiting for the previous session to stop")
            }
            _ if self.answered && active => ("waiting", "wait.delivery", "Waiting for permission delivery"),
            _ if self.pending && active => ("waiting", "operator.runtime", "Runtime permission needed"),
            "done" | "cancelled" => (last, "ticket.closed", "Closed"),
            _ if self.blocked => (
                "waiting",
                "dependency.open",
                "Waiting for prerequisites, a parent, or a verified external handoff",
            ),
            _ if self.gate => ("waiting", "operator.go", "Manual GO required"),
            "paused" => (last, "ticket.paused", "Paused"),
            "blocked" if self.failed => ("failed", "launch.failed", "Launch failed"),
            "blocked" => ("waiting", "operator.answer", "Operator input needed"),
            "waiting" => match self.wait_reason.as_deref() {
                Some("ci") => ("waiting", "wait.ci", "Waiting for CI"),
                Some("review") => ("waiting", "wait.review", "Waiting for review"),
                Some("network") => ("waiting", "wait.network", "Network retry scheduled"),
                Some("provider_limit") => ("waiting", "wait.limit", "Waiting for provider capacity"),
                _ => ("waiting", "wait.unspecified", "Waiting for a condition"),
            },
            _ if self.enabled.is_none() => ("waiting", "runner.missing", "Configure a project runner"),
            _ if self.enabled == Some(false) && !self.manual => {
                ("waiting", "runner.disabled", "Project runner is disabled")
            }
            _ if self.host == Some(false) => ("waiting", "wait.host", "Waiting for the configured host to reconnect"),
            "queued" if active => ("stopping", "stop.pending", "Waiting for the previous session to stop"),
            _ if self.phase.as_deref() == Some("running") => ("running", "attempt.running", "Running"),
            _ if active => ("assigned", "attempt.assigned", "Starting session"),
            "queued" if self.retry => ("waiting", "retry.scheduled", "Recovery retry is scheduled"),
            "queued" if self.full => ("queued", "capacity.project", "Project runner concurrency limit reached"),
            "queued" => ("queued", "queue.ready", "Queued"),
            _ if self.failed => ("failed", "launch.failed", "Launch failed"),
            _ => ("unknown", "attempt.unknown", "Execution state unknown"),
        };
        (task, state, code, label)
    }
}

// On databases predating manual admission there is no corresponding table.
// Keep this optional join until the manual-run migration is a prerequisite.
pub(crate) fn page(
    tx: &Transaction<'_>,
    owner: &str,
    hat: &str,
    ids: &[&str],
    ready: impl Fn(&str) -> bool,
) -> Result<HashMap<String, Projection>> {
    let keys = serde_json::to_string(ids)?;
    let mut manual = std::collections::HashSet::new();
    if tx.table_exists(None, "work_manual_runs")? {
        let mut stmt=tx.prepare("SELECT t.id FROM work_tickets t JOIN work_manual_runs m
          ON m.owner_id=t.owner_id AND m.ticket_id=t.id AND m.hat_id=t.hat_id AND m.project=t.project
          LEFT JOIN work_attempts a ON a.owner_id=m.owner_id AND a.ticket_id=m.ticket_id AND a.generation=m.generation
          WHERE t.owner_id=?1 AND t.hat_id=?2 AND t.id IN(SELECT value FROM json_each(?3)) AND m.cancelled=0 AND
          ((m.generation IS NULL AND m.queued_version=t.version AND t.status='queued') OR a.phase IN ('starting','running','stopping'))")?;
        for id in stmt.query_map(params![owner, hat, keys], |r| r.get::<_, String>(0))? {
            manual.insert(id?);
        }
    }
    let mut plans = std::collections::HashSet::new();
    if tx.table_exists(None, "work_pilot_members")? {
        let mut q=tx.prepare("SELECT m.ticket_id FROM work_pilot_members m JOIN work_pilot_runs r ON r.owner_id=m.owner_id AND r.id=m.run_id
            WHERE m.owner_id=?1 AND r.hat_id=?2 AND r.stopped IS NULL AND m.ticket_id IN (SELECT value FROM json_each(?3))")?;
        for id in q.query_map(params![owner, hat, keys], |r| r.get::<_, String>(0))? {
            plans.insert(id?);
        }
    }
    // Walk only the requested tickets' ancestor chains. CROSS JOIN keeps the
    // dependency index on the outside of each lookup even before ANALYZE.
    let sql="WITH busy AS (
      SELECT t.project,count(*) n FROM work_attempts a CROSS JOIN work_tickets t ON t.id=a.ticket_id AND t.owner_id=a.owner_id
      WHERE a.owner_id=?1 AND t.owner_id=?1 AND t.hat_id=?2 AND a.phase IN ('starting','running','stopping') GROUP BY t.project),
    ancestors(root,id) AS (
        SELECT id,parent_id FROM work_tickets WHERE owner_id=?1 AND hat_id=?2
        AND id IN(SELECT value FROM json_each(?3)) AND parent_id IS NOT NULL
        UNION
        SELECT a.root,p.parent_id FROM ancestors a CROSS JOIN work_tickets p ON p.id=a.id
        WHERE p.owner_id=?1 AND p.hat_id=?2 AND p.parent_id IS NOT NULL
    ),
    held AS MATERIALIZED (
        SELECT ticket_id FROM native_work_external_stewards WHERE owner_id=?1 AND hat_id=?2
    ),
    blocked_parents AS (
        SELECT a.root FROM ancestors a CROSS JOIN work_tickets p ON p.id=a.id
        WHERE p.owner_id=?1 AND p.hat_id=?2 AND (p.status IN ('paused','cancelled')
        OR p.id IN (SELECT ticket_id FROM held)
        OR EXISTS(SELECT 1 FROM work_ticket_dependencies d CROSS JOIN work_tickets dep ON dep.id=d.dependency_id
          WHERE d.owner_id=?1 AND d.hat_id=?2 AND d.ticket_id=p.id AND dep.owner_id=?1 AND dep.status<>'done'))
    )
    SELECT t.id,t.version,t.status,coalesce(json_extract(t.body,'$.manual_gate'),0),k.external_key,
      r.enabled,r.revision,r.host_id,coalesce(b.n>=r.concurrency,0),a.generation,a.phase,coalesce(a.next_check,a.retry_after),coalesce(a.effect_pending,0),
      EXISTS(SELECT 1 FROM pending p WHERE p.owner_id=t.owner_id AND p.session_id=a.session_id AND s.hat_id=t.hat_id AND s.lifecycle<>'deleted' AND p.state='open' AND NOT EXISTS(SELECT 1 FROM answer_queue aq WHERE aq.owner_id=p.owner_id AND aq.session_id=p.session_id AND aq.pending_id=p.pending_id)),
      EXISTS(SELECT 1 FROM work_ticket_dependencies d CROSS JOIN work_tickets dep ON dep.id=d.dependency_id AND dep.owner_id=d.owner_id WHERE d.owner_id=t.owner_id AND d.ticket_id=t.id AND dep.status<>'done')
      OR t.id IN (SELECT ticket_id FROM held) OR t.id IN (SELECT root FROM blocked_parents),
      a.launch_config,e.evidence,e.attach_generation,s.configuration_error IS NOT NULL OR coalesce(o.state IN ('failed','cancelled'),0),
      coalesce(a.stopping_since<=?4-180 AND a.phase='stopping',0),
      (SELECT h.at FROM work_ticket_history h
       WHERE h.owner_id=t.owner_id AND h.hat_id=t.hat_id AND h.ticket_id=t.id AND h.actor LIKE 'session:%'
        AND h.version>1 AND json_type(h.changes,'$.prerequisite') IS NULL
        AND (json_type(h.changes,'$.next_action') IS NOT NULL OR json_type(h.changes,'$.criteria') IS NOT NULL
          OR json_type(h.changes,'$.steps') IS NOT NULL OR json_type(h.changes,'$.result') IS NOT NULL)
       ORDER BY h.version DESC LIMIT 1),
      coalesce(a.question IS NOT NULL AND length(trim(a.question))>0 AND a.question=json_extract(t.body,'$.next_action') AND t.status='blocked' AND a.runtime_pending IS NULL,0),
      EXISTS(SELECT 1 FROM work_tickets child WHERE child.owner_id=t.owner_id AND child.hat_id=t.hat_id AND child.parent_id=t.id AND child.status<>'done'),
      EXISTS(SELECT 1 FROM pending p JOIN answer_queue aq ON aq.owner_id=p.owner_id AND aq.session_id=p.session_id AND aq.pending_id=p.pending_id
        WHERE p.owner_id=t.owner_id AND p.session_id=a.session_id AND s.hat_id=t.hat_id AND s.lifecycle<>'deleted' AND p.state='open'),
      CASE WHEN a.next_check IS NOT NULL THEN json_extract(a.feedback,'$.reason') END
    FROM work_tickets t
    LEFT JOIN work_import_keys k ON k.owner_id=t.owner_id AND k.hat_id=t.hat_id AND k.project=t.project AND k.ticket_id=t.id
    LEFT JOIN work_runners r ON r.owner_id=t.owner_id AND r.hat_id=t.hat_id AND r.project=t.project
    LEFT JOIN busy b ON b.project=t.project
    LEFT JOIN work_attempts a ON a.owner_id=t.owner_id AND a.ticket_id=t.id AND a.generation=(SELECT max(generation) FROM work_attempts WHERE ticket_id=t.id AND owner_id=t.owner_id)
    LEFT JOIN sessions s ON s.owner_id=t.owner_id AND s.id=a.session_id
    LEFT JOIN session_operations o ON o.owner_id=t.owner_id AND o.operation_id=a.session_id
    LEFT JOIN session_attach_evidence e ON e.owner_id=t.owner_id AND e.session_id=a.session_id
    WHERE t.owner_id=?1 AND t.hat_id=?2 AND t.id IN(SELECT value FROM json_each(?3))";
    let draining = tx.table_exists(None, "work_maintenance")? && super::maintenance::draining(tx, owner)?;
    let as_of = hennery_kernel::secret::unix_now();
    let mut stmt = tx.prepare(sql)?;
    let mut rows = stmt.query(params![owner, hat, keys, as_of])?;
    let mut result = HashMap::new();
    let mut hosts = HashMap::new();
    while let Some(row) = rows.next()? {
        let host = row
            .get::<_, Option<String>>(7)?
            .map(|h| *hosts.entry(h).or_insert_with_key(|id| ready(id)));
        let next_check: Option<i64> = row.get(11)?;
        let facts = Facts {
            status: row.get(2)?,
            gate: row.get(3)?,
            blocked: row.get(14)? || (row.get::<_, bool>(3)? && row.get(22)?),
            enabled: row.get(5)?,
            host,
            full: row.get(8)?,
            phase: row.get(10)?,
            manual: manual.contains(&row.get::<_, String>(0)?),
            pending: row.get(13)?,
            answered: !row.get::<_, bool>(13)? && row.get(23)?,
            uncertain: row.get(12)?,
            failed: row.get(18)?,
            retry: next_check.is_some_and(|v| v > as_of),
            verify_stop: row.get(19)?,
            wait_reason: row.get(24)?,
        };
        let generation: Option<i64> = row.get(9)?;
        let (task_state, execution_state, primary_reason, label) = match facts.classify() {
            (state, _, "ticket.paused" | "queue.ready" | "wait.host" | "capacity.project" | "retry.scheduled", _)
                if !facts.manual
                    && matches!(facts.status.as_str(), "queued" | "paused")
                    && generation.is_some_and(|n| n >= super::OUTCOME_LIMIT) =>
            {
                (
                    state,
                    "waiting",
                    "budget.exhausted",
                    "Total attempt limit reached. Review before Run now.",
                )
            }
            (state, _, "queue.ready" | "wait.host" | "capacity.project" | "retry.scheduled", _)
                if draining && facts.status == "queued" =>
            {
                (
                    state,
                    "waiting",
                    "maintenance.drain",
                    "Work admission paused for maintenance.",
                )
            }
            (state, _, "ticket.paused" | "queue.ready", _) if plans.contains(&row.get::<_, String>(0)?) => (
                state,
                "waiting",
                "plan.pending",
                "Approved for autopilot. Check timing, host and reservations in Projects.",
            ),
            other => other,
        };
        let launch = super::runner_session::Launch::read(row.get(15)?, row.get(16)?, row.get(17)?, None)?;
        result.insert(
            row.get(0)?,
            Projection {
                external_key: row.get(4)?,
                task_state,
                execution_state,
                primary_reason,
                label,
                generation,
                outcome_limit: super::OUTCOME_LIMIT,
                phase: facts.phase,
                next_check,
                runner_revision: row.get(6)?,
                host_ready: host,
                manual: facts.manual,
                launch_confirmed: launch.and_then(|l| l.actual.map(|_| l.confirmed)),
                ticket_version: row.get(1)?,
                last_progress_at: row.get(20)?,
                worker_question: row.get(21)?,
                as_of,
            },
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn list_and_detail_agree_without_mutating_the_queue() {
        let (_dir, state, identity) = crate::external_fixture::world();
        let store = &state.store;
        let owner = store.owner_id();
        let hat = identity.client.hat_id.unwrap();
        let id = store
            .create_ticket(
                &hat,
                "operator",
                &serde_json::from_value(serde_json::json!({"title":"Probe","project":"p","request_key":"probe"}))
                    .unwrap(),
            )
            .unwrap()
            .id;
        let dep = store
            .create_ticket(
                &hat,
                "operator",
                &serde_json::from_value(serde_json::json!({"title":"Other","project":"p","request_key":"other"}))
                    .unwrap(),
            )
            .unwrap()
            .id;
        let exec = |sql: &str| store.conn().execute_batch(sql).unwrap();
        let check = |online: bool, expected: &str| {
            let changes = store.conn().total_changes();
            let list = store.ticket_page_with_host(&hat, "", 50, Some(&|_| online)).unwrap();
            let card = list
                .tickets
                .iter()
                .find(|t| t.id == id)
                .unwrap()
                .projection
                .as_ref()
                .unwrap();
            let mut conn = store.conn();
            let tx = conn.transaction().unwrap();
            let one = page(&tx, owner, &hat, &[&id], |_| online).unwrap();
            assert_eq!(one[&id].primary_reason, expected);
            assert_eq!(card.primary_reason, expected);
            assert_eq!(card.execution_state, one[&id].execution_state);
            assert_eq!(card.host_ready, Some(online));
            assert_eq!(card.launch_confirmed, None);
            assert_eq!(changes, tx.total_changes());
        };
        store.conn().execute("INSERT INTO work_runners(owner_id,hat_id,project,host_id,agent,cwd,enabled,concurrency) VALUES(?1,?2,'p','host','fake','/project',0,1)",params![owner,hat]).unwrap();
        check(true, "runner.disabled");
        // Exercise the optional manual-run read on pre-migration and newer stores.
        exec(
            "CREATE TABLE IF NOT EXISTS work_manual_runs(owner_id,hat_id,project,ticket_id,actor,request_key,expected_version,runner_revision,queued_version,response,generation,cancelled DEFAULT 0)",
        );
        store.conn().execute("INSERT INTO work_manual_runs(owner_id,hat_id,project,ticket_id,actor,request_key,expected_version,runner_revision,queued_version,response)
          VALUES(?1,?2,'p',?3,'operator','one',1,1,1,'{}')",params![owner,hat,id]).unwrap();
        check(true, "queue.ready");
        check(false, "wait.host");
        exec("UPDATE work_manual_runs SET cancelled=1");
        check(true, "runner.disabled");
        exec("UPDATE work_runners SET enabled=1");
        check(false, "wait.host");
        store
            .conn()
            .execute(
                "INSERT INTO work_ticket_dependencies VALUES(?1,?2,?3,?4)",
                params![owner, hat, id, dep],
            )
            .unwrap();
        check(true, "dependency.open");
        exec("DELETE FROM work_ticket_dependencies");
        store.conn().execute("UPDATE work_tickets SET body=json_set(body,'$.manual_gate',json('true'),'$.status','paused'),status='paused' WHERE id=?1",[&id]).unwrap();
        check(true, "operator.go");
        store.conn().execute("UPDATE work_tickets SET body=json_set(body,'$.manual_gate',json('false'),'$.status','queued'),status='queued' WHERE id=?1",[&id]).unwrap();
        store.conn().execute("INSERT INTO work_attempts(owner_id,ticket_id,generation,host_id,agent,cwd,phase,budget,session_id) VALUES(?1,?2,1,'host','fake','/project','running',1,'session')",params![owner,dep]).unwrap();
        check(true, "capacity.project");
        store
            .conn()
            .execute("UPDATE work_attempts SET ticket_id=?1", [&id])
            .unwrap();
        exec("UPDATE work_tickets SET status='working',body=json_set(body,'$.status','working')");
        check(true, "attempt.running");
        exec("UPDATE work_runners SET enabled=0; UPDATE work_manual_runs SET cancelled=0,generation=1");
        check(true, "attempt.running");
        exec("UPDATE work_runners SET enabled=1");
        store.conn().execute("INSERT INTO pending(pending_id,session_id,kind,option_ids,payload,state,opened_at,owner_id) VALUES('permission','session','permission','[]','{}','open',1,?1)",[owner]).unwrap();
        check(true, "operator.runtime");
        exec("DELETE FROM pending; UPDATE work_attempts SET phase='stopping'");
        check(true, "stop.pending");
        exec("UPDATE work_attempts SET phase='stopped'");
        check(true, "attempt.unknown");
        exec("UPDATE sessions SET configuration_error='failed'");
        check(true, "launch.failed");
    }

    #[test]
    fn manual_start_never_needs_automatic_admission() {
        let mut f = Facts {
            status: "queued".into(),
            enabled: Some(false),
            manual: true,
            host: Some(true),
            ..Default::default()
        };
        assert_eq!(f.classify(), ("accepted", "queued", "queue.ready", "Queued"));
        f.status = "working".into();
        f.phase = Some("running".into());
        assert_eq!(f.classify().2, "attempt.running");
        f.manual = false;
        assert_eq!(f.classify().2, "runner.disabled");
    }
}
