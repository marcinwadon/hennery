//! Reservations belong to an exact generation, never a transient process.
//! The caller holds the same SQLite write transaction as session admission.
use super::super::{AdmissionKind, Runner, change, runner_in};
use crate::{store::Store, tickets::Ticket};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

pub(in crate::work_runner) struct Admission {
    pub(in crate::work_runner) kind: AdmissionKind,
    run: Option<String>,
    simulator: bool,
}

impl Admission {
    pub(in crate::work_runner) fn reserve(
        &self,
        tx: &Transaction<'_>,
        o: &str,
        t: &Ticket,
        r: &Runner,
        generation: i64,
    ) -> Result<()> {
        if let Some(run) = &self.run {
            tx.execute(
                "INSERT INTO work_pilot_slots(owner_id,run_id,ticket_id,generation,host_id,cwd,simulator)
              VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![o, run, t.id, generation, r.host_id, r.cwd, self.simulator],
            )?;
        }
        Ok(())
    }
}

pub(in crate::work_runner) fn manual(tx: &Transaction<'_>, o: &str, id: &str, actor: &str) -> Result<()> {
    let membership = tx
        .query_row(
            "SELECT r.stopped IS NULL FROM work_pilot_members m JOIN work_pilot_runs r
        ON r.owner_id=m.owner_id AND r.id=m.run_id WHERE m.owner_id=?1 AND m.ticket_id=?2",
            params![o, id],
            |r| r.get::<_, bool>(0),
        )
        .optional()?;
    if let Some(active) = membership {
        ensure!(
            !active
                && (actor == "operator:manual-run" || actor.starts_with("session:") && actor.ends_with(":manual-run")),
            "work_pilot_reserved"
        );
    }
    Ok(())
}

pub(in crate::work_runner) fn current(
    tx: &Transaction<'_>,
    o: &str,
    id: &str,
    generation: i64,
) -> Result<Option<Value>> {
    Ok(tx
        .query_row(
            "SELECT r.id,r.revision,r.expires,r.budget,
          (SELECT count(*) FROM work_pilot_slots WHERE owner_id=?1 AND run_id=r.id)
          FROM work_pilot_slots s JOIN work_pilot_runs r ON r.owner_id=s.owner_id AND r.id=s.run_id
          WHERE s.owner_id=?1 AND s.ticket_id=?2 AND s.generation=?3",
            params![o, id, generation],
            |r| {
                Ok(json!({"run_id":r.get::<_,String>(0)?,"revision":r.get::<_,i64>(1)?,
              "expires_at":r.get::<_,i64>(2)?,"budget":r.get::<_,i64>(3)?,"used":r.get::<_,i64>(4)?}))
            },
        )
        .optional()?)
}

type Candidate = (String, String, String, String);
pub(in crate::work_runner) fn candidates(store: &Store) -> Result<Vec<Candidate>> {
    let conn = store.conn();
    let mut q=conn.prepare("SELECT hat_id,project,id,host_id FROM (
      SELECT t.hat_id,t.project,t.id,r.host_id,v.starts,v.id AS run_id,m.external_key,
        row_number() OVER(PARTITION BY v.id,m.simulator ORDER BY m.external_key) AS pos
      FROM work_pilot_valid v
      JOIN work_pilot_members m ON m.owner_id=v.owner_id AND m.run_id=v.id
      JOIN work_tickets t ON t.owner_id=m.owner_id AND t.id=m.ticket_id AND t.hat_id=v.hat_id AND t.project=v.project
      JOIN work_runners r ON r.owner_id=t.owner_id AND r.hat_id=t.hat_id AND r.project=t.project
      WHERE v.owner_id=?1 AND t.status='paused' AND v.starts<=unixepoch()
      AND NOT EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=t.owner_id AND a.ticket_id=t.id)
      AND NOT EXISTS(SELECT 1 FROM work_ticket_dependencies d JOIN work_tickets p ON p.id=d.dependency_id AND p.owner_id=t.owner_id
         WHERE d.owner_id=t.owner_id AND d.ticket_id=t.id AND p.status<>'done')
      AND NOT EXISTS(SELECT 1 FROM work_pilot_slots s JOIN work_attempts w
        ON w.owner_id=s.owner_id AND w.ticket_id=s.ticket_id AND w.generation=s.generation
        WHERE s.owner_id=v.owner_id AND s.run_id=v.id AND w.phase IN ('starting','running','stopping'))
      ) WHERE pos=1 ORDER BY starts,run_id,external_key")?;
    Ok(
        q.query_map([store.owner_id()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?,
    )
}

// A stale candidate cannot wake a manually paused or previously run ticket.
pub(in crate::work_runner) fn stage(
    store: &Store,
    tx: &Transaction<'_>,
    hat: &str,
    p: &str,
    id: &str,
    host: &str,
) -> Result<bool> {
    let o = store.owner_id();
    if !tx.query_row("SELECT EXISTS(SELECT 1 FROM work_pilot_members m JOIN work_pilot_valid v
        ON v.owner_id=m.owner_id AND v.id=m.run_id JOIN work_tickets t ON t.owner_id=m.owner_id AND t.id=m.ticket_id
        WHERE m.owner_id=?1 AND m.ticket_id=?2 AND t.hat_id=?3 AND t.project=?4 AND t.status='paused' AND v.starts<=unixepoch()
        AND NOT EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=?1 AND a.ticket_id=?2))",
        params![o,id,hat,p],|r|r.get::<_,bool>(0))?{return Ok(false)}
    let Some(r) = runner_in(tx, o, hat, p)? else {
        return Ok(false);
    };
    let t = store.get_ticket_in(tx, hat, id)?;
    if r.host_id != host
        || admit(tx, o, &t, &r, false)?.is_none()
        || super::super::manual_run::blocker(tx, store, &t, Some(&r))?.is_some()
    {
        return Ok(false);
    }
    change(
        store,
        tx,
        &t,
        "queued",
        "Selected by the operator for this offline plan",
    )?;
    Ok(true)
}

// Existing sessions count against capacity. Ordinary work retains its own
// scheduling when there is no competing plan reservation.
pub(super) fn capacity(
    tx: &Transaction<'_>,
    o: &str,
    r: &Runner,
    pilot: bool,
    simulator: bool,
) -> Result<Option<&'static str>> {
    let mut q = tx.prepare(
        "SELECT coalesce(s.host_id,a.host_id),coalesce(s.cwd,a.cwd),s.run_id IS NOT NULL,
        coalesce(s.simulator,EXISTS(SELECT 1 FROM json_each(t.body,'$.plan_resources') WHERE value='simulator'))
        FROM work_attempts a JOIN work_tickets t ON t.owner_id=a.owner_id AND t.id=a.ticket_id
        LEFT JOIN work_pilot_slots s ON s.owner_id=a.owner_id AND s.ticket_id=a.ticket_id AND s.generation=a.generation
        WHERE a.owner_id=?1 AND a.phase IN ('reserved','starting','running','stopping')",
    )?;
    let mut rows = q.query([o])?;
    let (mut total, mut local, mut any, mut here) = (0, 0, false, false);
    while let Some(row) = rows.next()? {
        let host: String = row.get(0)?;
        let cwd: String = row.get(1)?;
        let leased: bool = row.get(2)?;
        any |= leased;
        total += 1;
        if host.is_empty() && pilot {
            return Ok(Some("stop.verify"));
        }
        if r.host_id == host {
            local += 1;
            here |= leased;
            if pilot || leased {
                let a = std::path::Path::new(&r.cwd);
                let b = std::path::Path::new(&cwd);
                if a.starts_with(b) || b.starts_with(a) {
                    return Ok(Some("capacity.checkout"));
                }
                if simulator && row.get::<_, bool>(3)? {
                    return Ok(Some("capacity.simulator"));
                }
            }
        }
    }
    Ok(if (pilot || here) && local >= 2 {
        Some("capacity.host")
    } else if (pilot || any) && total >= 4 {
        Some("capacity.global")
    } else {
        None
    })
}

pub(in crate::work_runner) fn admit(
    tx: &Transaction<'_>,
    o: &str,
    t: &Ticket,
    r: &Runner,
    manual: bool,
) -> Result<Option<Admission>> {
    let member = tx
        .query_row(
            "SELECT run_id,simulator FROM work_pilot_members WHERE owner_id=?1 AND ticket_id=?2",
            params![o, t.id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?;
    let simulator = t.plan_resources.iter().any(|x| x == "simulator");
    let run = if let Some((id, sim)) = member
        && !manual
    {
        if !r.enabled || sim!=simulator || t.parent_id.is_some() || t.source.is_some() || t.archived || !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_pilot_valid v WHERE v.owner_id=?1 AND v.id=?2 AND v.hat_id=?3 AND v.project=?4
            AND starts<=unixepoch() AND (SELECT count(*) FROM work_pilot_slots WHERE owner_id=?1 AND run_id=?2)<v.budget
            AND NOT EXISTS(SELECT 1 FROM work_pilot_members m JOIN work_tickets x ON x.owner_id=m.owner_id AND x.id=m.ticket_id
              WHERE m.owner_id=?1 AND m.run_id=?2 AND x.status='blocked')
            AND NOT EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=?1 AND a.ticket_id=?5 AND a.effect_pending=1))",
            params![o,id,t.hat_id,t.project,t.id],|row|row.get::<_,bool>(0))?{return Ok(None)}
        Some(id)
    } else {
        None
    };
    if capacity(tx, o, r, run.is_some(), simulator)?.is_some() {
        return Ok(None);
    }
    Ok(Some(Admission {
        kind: if run.is_some() {
            AdmissionKind::PlanAutopilot
        } else {
            AdmissionKind::for_attempt(manual)
        },
        run,
        simulator,
    }))
}

// A closed window never becomes a future ordinary queue grant. Hold the
// physical reservation through stopping, even if the host becomes unreachable.
pub(in crate::work_runner) fn maintain(store: &Store, tx: &Transaction<'_>) -> Result<()> {
    let o = store.owner_id();
    tx.execute("UPDATE work_pilot_runs AS r SET stopped=CASE WHEN expires<=unixepoch() THEN 'expired'
        WHEN NOT EXISTS(SELECT 1 FROM work_pilot_valid v WHERE v.owner_id=?1 AND v.id=r.id) THEN 'policy_changed'
        WHEN NOT EXISTS(SELECT 1 FROM work_pilot_members m JOIN work_tickets t ON t.owner_id=m.owner_id AND t.id=m.ticket_id
            WHERE m.owner_id=?1 AND m.run_id=r.id AND t.status<>'done') THEN 'complete'
        ELSE 'budget' END,ended=unixepoch()
      WHERE r.owner_id=?1 AND stopped IS NULL AND (
        NOT EXISTS(SELECT 1 FROM work_pilot_valid v WHERE v.owner_id=?1 AND v.id=r.id)
        OR NOT EXISTS(SELECT 1 FROM work_pilot_members m JOIN work_tickets t ON t.owner_id=m.owner_id AND t.id=m.ticket_id
            WHERE m.owner_id=?1 AND m.run_id=r.id AND t.status<>'done')
        OR ((SELECT count(*) FROM work_pilot_slots WHERE owner_id=?1 AND run_id=r.id)>=budget
          AND NOT EXISTS(SELECT 1 FROM work_pilot_slots s JOIN work_attempts a
            ON a.owner_id=s.owner_id AND a.ticket_id=s.ticket_id AND a.generation=s.generation
            WHERE s.owner_id=?1 AND s.run_id=r.id AND a.phase IN ('starting','running'))))",[o])?;
    hold(store, tx, None)
}

pub(super) fn hold(store: &Store, tx: &Transaction<'_>, run: Option<&str>) -> Result<()> {
    let o = store.owner_id();
    let mut q=tx.prepare("SELECT t.hat_id,t.id FROM work_pilot_members m JOIN work_pilot_runs r ON r.owner_id=m.owner_id AND r.id=m.run_id
       JOIN work_tickets t ON t.owner_id=m.owner_id AND t.id=m.ticket_id
       WHERE m.owner_id=?1 AND (?2 IS NULL OR r.id=?2) AND r.stopped IS NOT NULL AND t.status IN ('queued','working','waiting')
       AND NOT EXISTS(SELECT 1 FROM work_manual_runs x WHERE x.owner_id=m.owner_id AND x.ticket_id=m.ticket_id AND x.cancelled=0
           AND (x.generation IS NULL OR EXISTS(SELECT 1 FROM work_attempts w WHERE w.owner_id=m.owner_id AND w.ticket_id=m.ticket_id AND w.generation=x.generation AND w.phase IN('starting','running','stopping'))))
       AND NOT EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=m.owner_id AND a.ticket_id=m.ticket_id AND a.effect_pending=1)")?;
    let rows = q
        .query_map(params![o, run], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(q);
    for (hat, id) in rows {
        let t = store.get_ticket_in(tx, &hat, &id)?;
        change(
            store,
            tx,
            &t,
            "paused",
            "Autopilot stopped. Review the project plan and use Run now for a single manual attempt.",
        )?;
    }
    Ok(())
}
