use super::{Runner, runner_in};
use crate::{
    store::Store,
    tickets::{Ticket, UpdateTicket},
};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::json;

pub(super) fn explanation(code: &str) -> Option<&'static str> {
    Some(match code {
        "work_manual_gate" => "Manual GO gates require operator approval and never run an agent",
        "work_manual_state" => "Only paused or queued tickets can be started manually",
        "work_manual_prerequisites" => "Waiting for prerequisites, a parent, or a verified external handoff",
        "work_manual_pending" => "A manual start is already queued for this ticket",
        "work_manual_runner" => "Configure a project runner host, folder, and agent before starting",
        _ => return None,
    })
}

pub(super) fn blocker(
    tx: &Transaction<'_>,
    store: &Store,
    ticket: &Ticket,
    runner: Option<&Runner>,
) -> Result<Option<&'static str>> {
    if ticket.manual_gate {
        return Ok(Some("work_manual_gate"));
    }
    if ticket.archived || !matches!(ticket.status.as_str(), "paused" | "queued") {
        return Ok(Some("work_manual_state"));
    }
    let Some(runner) = runner else {
        return Ok(Some("work_manual_runner"));
    };
    let owner = store.owner_id();
    if !crate::delegation_runtime::same_hat_in(tx, owner, &runner.host_id, &ticket.hat_id, &runner.cwd)? {
        return Ok(Some("source_hat"));
    }
    let (active, uncertain, blocked): (bool, bool, bool) = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2
             AND phase IN ('reserved','starting','running','stopping')),
             coalesce((SELECT effect_pending FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2
                 ORDER BY generation DESC LIMIT 1),0),
             EXISTS(SELECT 1 FROM work_ticket_dependencies d JOIN work_tickets p
                 ON p.owner_id=d.owner_id AND p.id=d.dependency_id
                 WHERE d.owner_id=?1 AND d.ticket_id=?2 AND p.status<>'done')
             OR EXISTS(SELECT 1 FROM native_work_external_stewards WHERE owner_id=?1 AND ticket_id=?2)
             OR (?3 IS NOT NULL AND NOT EXISTS(SELECT 1 FROM work_unpaused_tickets WHERE owner_id=?1 AND id=?3))",
        params![owner, ticket.id, ticket.parent_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(if uncertain {
        Some("effect_uncertain")
    } else if active {
        Some("ticket_active")
    } else if blocked {
        Some("work_manual_prerequisites")
    } else {
        None
    })
}

#[derive(Serialize)]
pub(super) struct State {
    state: &'static str,
    generation: Option<i64>,
}

pub(super) fn state_in(tx: &Transaction<'_>, owner: &str, ticket: &Ticket) -> Result<Option<State>> {
    Ok(tx.query_row(
        "SELECT m.generation, a.phase FROM work_manual_runs m
         LEFT JOIN work_attempts a ON a.owner_id=m.owner_id AND a.ticket_id=m.ticket_id AND a.generation=m.generation
         WHERE m.owner_id=?1 AND m.ticket_id=?2 AND m.hat_id=?3 AND m.project=?4 AND m.cancelled=0
         AND ((m.generation IS NULL AND m.queued_version=?5 AND ?6='queued') OR a.phase IN ('starting','running','stopping'))
         ORDER BY m.sequence DESC LIMIT 1",
        params![owner, ticket.id, ticket.hat_id, ticket.project, ticket.version, ticket.status],
        |row| {
            let phase: Option<String> = row.get(1)?;
            Ok(State {
                state: match phase.as_deref() {
                    Some("stopping") => "stopping",
                    Some(_) => "running",
                    None => "queued",
                },
                generation: row.get(0)?,
            })
        },
    ).optional()?)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn request_in(
    tx: &Transaction<'_>,
    store: &Store,
    hat: &str,
    project: Option<&str>,
    id: &str,
    expected_version: i64,
    runner_revision: i64,
    key: &str,
    actor: &str,
) -> Result<Ticket> {
    ensure!(
        expected_version > 0
            && runner_revision > 0
            && !key.trim().is_empty()
            && key.len() <= 160
            && !key.contains('\0'),
        "invalid"
    );
    let owner = store.owner_id();
    let ticket = store.get_ticket_in(tx, hat, id)?;
    ensure!(project.is_none_or(|project| ticket.project == project), "not_found");
    let prior: Option<(String, i64, i64, String)> = tx
        .query_row(
            "SELECT ticket_id,expected_version,runner_revision,response FROM work_manual_runs
         WHERE owner_id=?1 AND hat_id=?2 AND actor=?3 AND request_key=?4",
            params![owner, hat, actor, key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    if let Some((saved_id, saved_version, saved_revision, response)) = prior {
        ensure!(
            saved_id == id && saved_version == expected_version && saved_revision == runner_revision,
            "ticket_request_conflict"
        );
        return Ok(serde_json::from_str(&response)?);
    }
    ensure!(ticket.version == expected_version, "version_conflict");
    ensure!(!super::maintenance::draining(tx, owner)?, "work_draining");
    super::autopilot::manual(tx, owner, id, actor)?;
    let runner = runner_in(tx, owner, hat, &ticket.project)?;
    if let Some(code) = blocker(tx, store, &ticket, runner.as_ref())? {
        anyhow::bail!(code);
    }
    ensure!(
        runner.is_some_and(|runner| runner.revision == runner_revision),
        "work_runner_revision"
    );
    ensure!(state_in(tx, owner, &ticket)?.is_none(), "work_manual_pending");
    let queued = if ticket.status == "queued" {
        store.ticket_fact_in(
            tx,
            hat,
            id,
            actor,
            "Manual start requested",
            &json!({"manual_run": true}),
        )?
    } else {
        store.update_ticket_in(
            tx,
            hat,
            id,
            actor,
            &UpdateTicket {
                expected_version,
                request_key: key.to_owned(),
                status: Some("queued".into()),
                ..Default::default()
            },
        )?
    };
    tx.execute(
        "INSERT INTO work_manual_runs(owner_id,hat_id,project,ticket_id,actor,request_key,expected_version,runner_revision,queued_version,response)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![owner, hat, queued.project, id, actor, key, expected_version, runner_revision, queued.version, serde_json::to_string(&queued)?],
    )?;
    Ok(queued)
}
