//! Ordinary Work questions. Transports establish principal and consent in the
//! same transaction before calling these functions.
use crate::{store::Store, tickets::Ticket};
use anyhow::{Result, ensure};
use hennery_kernel::secret::unix_now;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const QUESTION_TTL: i64 = 7 * 24 * 60 * 60;

#[derive(Serialize)]
pub(crate) struct Question {
    decision_id: String,
    ticket_id: String,
    kind: &'static str,
    version: i64,
    generation: i64,
    text: String,
    status: &'static str,
    expires_at: i64,
    link: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Answer {
    ticket_id: String,
    decision_id: String,
    expected_version: i64,
    generation: i64,
    request_key: String,
    answer: String,
}

fn scoped_ticket(tx: &Transaction<'_>, store: &Store, hat: &str, project: &str, id: &str) -> Result<Ticket> {
    let ticket = store.get_ticket_in(tx, hat, id).map_err(|error| {
        if error.to_string() == "ticket_not_found" {
            anyhow::anyhow!("not_found")
        } else {
            error
        }
    })?;
    ensure!(ticket.project == project, "not_found");
    Ok(ticket)
}

pub(crate) fn record_in(tx: &Transaction<'_>, store: &Store, ticket: &Ticket, session: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO work_ordinary_questions(owner_id,id,ticket_id,generation,ticket_version,expires_at)
         SELECT ?1,?3,a.ticket_id,a.generation,?4,?5 FROM work_attempts a
         WHERE a.owner_id=?1 AND a.ticket_id=?2 AND a.session_id=?6
           AND a.effect_pending=0 AND a.runtime_pending IS NULL AND a.question IS NOT NULL",
        params![
            store.owner_id(),
            ticket.id,
            uuid::Uuid::now_v7().simple().to_string(),
            ticket.version,
            unix_now() + QUESTION_TTL,
            session
        ],
    )?;
    Ok(())
}

pub(crate) fn current_in(
    tx: &Transaction<'_>,
    store: &Store,
    hat: &str,
    project: &str,
    ticket_id: &str,
) -> Result<Option<Question>> {
    let ticket = scoped_ticket(tx, store, hat, project, ticket_id)?;
    Ok(open_question_in(tx, store, &ticket)?.filter(|question| question.expires_at > unix_now()))
}

fn open_question_in(tx: &Transaction<'_>, store: &Store, ticket: &Ticket) -> Result<Option<Question>> {
    if ticket.status != "blocked" || ticket.manual_gate || ticket.archived {
        return Ok(None);
    }
    Ok(tx.query_row(
        "SELECT q.id,q.generation,q.expires_at,a.question
         FROM work_ordinary_questions q
         JOIN work_attempts a ON a.owner_id=q.owner_id AND a.ticket_id=q.ticket_id AND a.generation=q.generation
         JOIN work_runners r ON r.owner_id=q.owner_id AND r.hat_id=?4 AND r.project=?5
         JOIN hosts host ON host.owner_id=r.owner_id AND host.id=r.host_id AND host.revoked_at IS NULL
         WHERE q.owner_id=?1 AND q.ticket_id=?2 AND q.ticket_version=?3
         AND a.generation=(SELECT max(x.generation) FROM work_attempts x WHERE x.owner_id=?1 AND x.ticket_id=?2)
         AND a.question=?6 AND a.effect_pending=0 AND a.runtime_pending IS NULL
         AND r.host_id=a.host_id AND r.agent=a.agent AND r.cwd=a.cwd
         AND a.phase IN ('stopping','stopped')
         AND (a.phase<>'stopping' OR a.stopping_since IS NULL OR a.stopping_since>unixepoch()-180)
         AND NOT EXISTS(SELECT 1 FROM pending p WHERE p.owner_id=a.owner_id AND p.session_id=a.session_id AND p.state='open')",
        params![store.owner_id(),ticket.id,ticket.version,ticket.hat_id,ticket.project,ticket.next_action],
        |row| Ok(Question {
            decision_id: row.get(0)?,
            generation: row.get(1)?,
            expires_at: row.get(2)?,
            text: {
                let text: String = row.get(3)?;
                crate::redact::text(&text).unwrap_or(text)
            },
            ticket_id: ticket.id.clone(),
            kind: "ordinary_work_question",
            status: "open",
            version: ticket.version,
            link: format!("/work?hat={}&ticket={}",ticket.hat_id,ticket.id),
        }),
    ).optional()?)
}

pub(crate) fn answer_in(
    tx: &Transaction<'_>,
    store: &Store,
    hat: &str,
    project: &str,
    input: Answer,
    principal: &str,
    consent_id: &str,
) -> Result<Value> {
    let text = input.answer.trim();
    ensure!(
        input.expected_version > 0
            && input.generation > 0
            && uuid::Uuid::parse_str(&input.decision_id).is_ok()
            && !input.request_key.trim().is_empty()
            && input.request_key.len() <= 128
            && !input.request_key.contains('\0')
            && !text.is_empty()
            && input.answer.len() <= 6000
            && !input.answer.contains('\0'),
        "invalid_arguments",
    );
    let ticket = scoped_ticket(tx, store, hat, project, &input.ticket_id)?;
    let owner = store.owner_id();
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&(hat, project, &input))?));
    if let Some((saved, response)) = tx
        .query_row(
            "SELECT digest,response FROM work_decision_receipts
         WHERE owner_id=?1 AND principal=?2 AND consent_id=?3 AND request_key=?4",
            params![owner, principal, consent_id, input.request_key],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
    {
        ensure!(saved == digest, "ticket_request_conflict");
        return Ok(serde_json::from_str(&response)?);
    }
    let question = open_question_in(tx, store, &ticket)?.ok_or_else(|| anyhow::anyhow!("work_decision_conflict"))?;
    ensure!(
        question.decision_id == input.decision_id
            && question.generation == input.generation
            && question.version == input.expected_version,
        "work_decision_conflict",
    );
    ensure!(question.expires_at > unix_now(), "work_decision_expired");
    let actor = format!("work-answer:{principal}");
    // The domain edit receipt uses a key namespaced by consent as well.
    let key = format!("decision-{consent_id}-{digest}");
    let updated = crate::work_runner::apply_answer_in(
        tx,
        store,
        &ticket,
        &actor,
        input.expected_version,
        key,
        format!("Delegated response within existing ticket scope: {text}"),
        false,
    )?;
    let automatic: bool = tx.query_row(
        "SELECT enabled FROM work_runners WHERE owner_id=?1 AND hat_id=?2 AND project=?3",
        params![owner, hat, project],
        |row| row.get(0),
    )?;
    let response = json!({
        "decision_id": question.decision_id, "ticket_id": ticket.id,
        "generation": question.generation, "version": updated.version, "status": updated.status,
        "execution": if automatic { "automatic_queue" } else { "manual_start_required" },
    });
    tx.execute(
        "INSERT INTO work_decision_receipts(owner_id,principal,consent_id,request_key,decision_id,digest,response)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            owner,
            principal,
            consent_id,
            input.request_key,
            input.decision_id,
            digest,
            serde_json::to_string(&response)?
        ],
    )?;
    Ok(response)
}
