//! Operator prompts share the delegated dispatch FIFO and its durable receipts.
use crate::{
    content::{Checked, MAX_TEXT_TOTAL},
    delegation_queue::{MAX_QUEUE, MAX_QUEUE_BYTES},
    external_continuation::{self, Scope},
    hub::Hub,
    store::{Store, now},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use hennery_proto::{
    frames::{Capability, CollectorFrame},
    plugin::InputOrigin,
    rest::{QueuedPrompt, StoredBlock},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::BTreeSet;

fn retryable_failure(code: Option<&str>) -> bool {
    matches!(
        code,
        Some(
            "configuration_unavailable"
                | "configuration_mismatch"
                | "previous_turn_failed"
                | "runtime_unavailable"
                | "auth_required"
                | "agent_not_logged_in"
                | "host_offline"
                | "operator_resume_unsupported"
        )
    )
}

/// What a continuation says, whoever's it is.
pub(crate) const CONTINUE_TEXT: &str = "Continue the interrupted task from where you left off.";
/// `session_operations.digest` of a generated continuation, and of one the
/// operator edited or retried, which is their own message from then on. An
/// ordinary operator prompt has none.
const CONTINUATION: &str = "continuation";
const TAKEN_OVER: &str = "continuation-edited";
/// The time in ms (0: none) of an edited schedule that the host refused before
/// it. The refusal's short delay takes `retry_after`, so the time moves into the
/// mark, `continuation-edited:<ms>`. `o` is the row's operation.
const KEPT_TIME: &str =
    "(CASE WHEN o.digest LIKE 'continuation-edited:%' THEN CAST(substr(o.digest,21) AS INTEGER) ELSE 0 END)";
/// A generated row: `q` its queue row, `o` its operation, ?3 the first mark
/// above and ?4 the generated payload. A row without a mark is known by its text
/// only while never refused, which is one an older collector scheduled: a refusal
/// delays an ordinary message too, and that must never be deleted.
const GENERATED: &str = "(o.digest=?3 OR (o.digest='' AND q.busy_refusals=0 AND q.retry_after>0 AND q.payload=?4))";

pub(crate) fn bounds(
    tx: &Transaction<'_>,
    owner: &str,
    target: &str,
    exclude: &str,
    bytes: i64,
    attachment_bytes: i64,
) -> Result<()> {
    let (count, used, attachments): (i64, i64, i64) = tx.query_row(
        "SELECT COUNT(*),COALESCE(SUM(length(CAST(payload AS BLOB))),0),COALESCE(SUM(image_bytes),0)
         FROM session_dispatch_queue WHERE owner_id = ?1 AND target_id=?2 AND operation_id<>?3
         AND state IN ('queued','waiting_config','awaiting_reconciliation','steering','uncertain')",
        params![owner, target, exclude],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        count < MAX_QUEUE
            && used + bytes <= MAX_QUEUE_BYTES
            && attachments + attachment_bytes <= crate::delegation_queue::MAX_QUEUE_ATTACHMENT_BYTES,
        "queue_full"
    );
    Ok(())
}

fn hashes(tx: &Transaction<'_>, owner: &str, operation: &str) -> Result<BTreeSet<String>> {
    let mut stmt = tx.prepare("SELECT sha256 FROM prompt_queue_attachments WHERE owner_id = ?1 AND operation_id=?2")?;
    Ok(stmt
        .query_map(params![owner, operation], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn failure_reason(code: &str) -> String {
    if let Some(reason) = code.strip_prefix("steering_rejected:") {
        return format!("Steering was rejected. {reason}");
    }
    match code {
        "session_closed" | "endpoint_unavailable" => {
            "The session was closed. Copy this message to send it in another session."
        }
        "hat_changed" => "The session moved to another hat. Review it before sending again.",
        "auth_required" | "agent_not_logged_in" => "The agent is signed out. Sign in before sending again.",
        "configuration_mismatch" | "configuration_unavailable" | "config_fence" => {
            "The agent could not confirm the session settings. Review them before sending again."
        }
        "not_delivered" => "The host did not confirm delivery. Check the transcript before sending again.",
        "runtime_unavailable" => "The agent runtime is unavailable. Restore it before sending again.",
        "agent_has_no_record" => "The agent no longer has this session. Copy this message to a new session.",
        "previous_turn_failed" => "The previous turn failed. Review the transcript before sending again.",
        "image_unavailable" => "An attached image is unavailable. Attach it again before sending.",
        "scheduling_disabled" => "The hat no longer lets sessions schedule their own turns.",
        "host_revoked" => "The host was revoked. Copy this message to a session on a paired host.",
        "host_offline" => "The host is offline. Copy or resend this message after it reconnects.",
        "operator_resume_unsupported" => {
            "This host needs hennery 0.3.0 to resume and send. Update the host before sending again."
        }
        _ => "The session could not accept this message. Review its status before sending again.",
    }
    .into()
}

impl Store {
    /// Rehydrate the stored queue payload for either ordinary or steering admission.
    pub(crate) fn queued_content(
        &self,
        blocks: &[StoredBlock],
        images: bool,
        files: bool,
    ) -> Result<Option<Vec<serde_json::Value>>> {
        let mut sent = Vec::with_capacity(blocks.len());
        for block in blocks {
            match block {
                StoredBlock::Text { text } => sent.push(serde_json::json!({"type":"text","text":text})),
                StoredBlock::Image { mime_type, sha256, .. } => {
                    let Some(bytes) = self
                        .attachments
                        .as_deref()
                        .filter(|_| images)
                        .and_then(|dir| crate::attachments::read(dir, sha256).ok().flatten())
                    else {
                        return Ok(None);
                    };
                    sent.push(serde_json::json!({"type":"image","mimeType":mime_type,"data":STANDARD.encode(bytes)}));
                }
                StoredBlock::File {
                    name,
                    mime_type,
                    sha256,
                    ..
                } => {
                    let Some(bytes) = self
                        .attachments
                        .as_deref()
                        .filter(|_| files)
                        .and_then(|dir| crate::attachments::read(dir, sha256).ok().flatten())
                    else {
                        return Ok(None);
                    };
                    sent.push(serde_json::json!({"type":"file","name":name,"mimeType":mime_type,"data":STANDARD.encode(bytes)}));
                }
                StoredBlock::PluginContext { .. } => anyhow::bail!("invalid queued content"),
            }
        }
        Ok(Some(sent))
    }

    /// Also used to keep immediate prompts behind an accepted FIFO head.
    pub fn prompt_must_queue(&self, session: &str) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT open_turn_id IS NOT NULL OR lifecycle='parked' OR activity='blocked' OR prompt_queue_held<>0
             OR EXISTS(SELECT 1 FROM pending p WHERE p.owner_id = ?1 AND p.session_id=?2 AND p.state='open')
             OR EXISTS(SELECT 1 FROM session_dispatch_queue q WHERE q.owner_id = ?1 AND q.target_id=?2 AND q.state IN ('queued','waiting_config','awaiting_reconciliation','steering'))
             FROM sessions WHERE owner_id = ?1 AND id=?2", params![self.owner_id(),session], |r| r.get(0),
        )?)
    }

    /// Materialize a validated attachment under the same lock and transaction as its queue or event link.
    pub(super) fn store_queued_attachment_in(&self, tx: &Transaction<'_>, image: &crate::content::Image) -> Result<()> {
        tx.execute(
            "INSERT INTO attachments(owner_id,sha256,mime,size,created_at) VALUES (?1,?2,?3,?4,?5)
                 ON CONFLICT(owner_id,sha256) DO NOTHING",
            params![
                self.owner_id(),
                image.sha256,
                image.mime,
                image.bytes.len() as i64,
                now()
            ],
        )?;
        let dir = self.attachments.as_deref().context("attachment storage unavailable")?;
        crate::attachments::write(dir, &image.sha256, &image.bytes)?;
        Ok(())
    }

    pub fn enqueue_operator_prompt(&self, session: &str, prompt: &Checked) -> Result<String> {
        match self.enqueue_operator_prompt_with_key(session, prompt, None)? {
            crate::prompt_receipts::PromptReceipt::Queued { queue_id } => Ok(queue_id),
            crate::prompt_receipts::PromptReceipt::Turn { .. } => anyhow::bail!("unexpected turn receipt"),
        }
    }

    pub fn enqueue_operator_prompt_with_key(
        &self,
        session: &str,
        prompt: &Checked,
        key: Option<&crate::prompt_receipts::PromptRequestKey>,
    ) -> Result<crate::prompt_receipts::PromptReceipt> {
        self.admit_operator_followup(session, prompt, key, None)
    }

    pub(crate) fn admit_operator_followup(
        &self,
        session: &str,
        prompt: &Checked,
        key: Option<&crate::prompt_receipts::PromptRequestKey>,
        steering: Option<&Hub>,
    ) -> Result<crate::prompt_receipts::PromptReceipt> {
        self.admit_independent_followup(session, prompt, key, steering, None, None)
    }

    pub fn hat_auto_continue(&self, hat: &str, change: Option<bool>) -> Result<Option<bool>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: Option<bool> = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM hat_auto_continue WHERE owner_id=?1 AND hat_id=?2)
             FROM hats WHERE owner_id=?1 AND id=?2 AND NOT EXISTS(
                 SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2)",
                params![self.owner_id(), hat],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else { return Ok(None) };
        let mut dropped = Vec::new();
        if let Some(enabled) = change
            && enabled != current
        {
            tx.execute(
                if enabled {
                    "INSERT INTO hat_auto_continue(owner_id,hat_id) VALUES (?1,?2)"
                } else {
                    "DELETE FROM hat_auto_continue WHERE owner_id=?1 AND hat_id=?2"
                },
                params![self.owner_id(), hat],
            )?;
            if !enabled {
                // The operator's queue keeps its messages. A client's
                // continuation runs on this switch alone, so it ends with it.
                dropped = self.abandon_unsent_continuations_in(&tx, hat)?;
                external_continuation::cancel_in(&tx, self.owner_id(), Scope::Hat(hat), "auto_continue_off")?;
            }
        }
        tx.commit()?;
        self.remove_files(&conn, &dropped);
        Ok(Some(change.unwrap_or(current)))
    }

    // Only applied failures reach this path. Never convert peer, work or
    // external input into operator authority, or release an explicit park. A
    // turn of an external client is continued by that client, in its ledger.
    pub(crate) fn auto_continue_in(
        &self,
        tx: &Transaction<'_>,
        session: &str,
        turn: &str,
        event: i64,
        error: &str,
        ts: &str,
    ) -> Result<()> {
        let origin: Option<String> = tx
            .query_row(
                "SELECT t.input_origin FROM sessions s
                 JOIN hat_auto_continue a ON a.owner_id=s.owner_id AND a.hat_id=s.hat_id
                 JOIN turns t ON t.owner_id=s.owner_id AND t.session_id=s.id
                 WHERE s.owner_id=?1 AND s.id=?2 AND t.turn_id=?3 AND s.prompt_queue_held=0
                 AND json_extract(t.input_origin,'$.kind') IN ('operator','external_client','scheduled')",
                params![self.owner_id(), session, turn],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(origin) = origin
            && let Some(at) = hennery_view::limit::reset_at_ms(error, ts)
        {
            let origin: InputOrigin = serde_json::from_str(&origin)?;
            let scheduled = if matches!(origin, InputOrigin::ExternalClient { .. }) {
                self.schedule_external_continuation_in(tx, session, turn, event, at)
            } else {
                self.insert_followup_in(tx, session, &Self::continuation_prompt()?, Some((event, at)))
                    .and_then(|id| match &origin {
                        // It goes on as what it was, never as the operator's.
                        InputOrigin::Scheduled { .. } => self.set_scheduled_origin_in(tx, &id, &origin),
                        _ => Ok(()),
                    })
            };
            match scheduled {
                Ok(()) => (),
                Err(err)
                    if matches!(
                        err.to_string().as_str(),
                        "continuation_unavailable" | "queue_unavailable" | "host_revoked" | "queue_full"
                    ) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    /// A newer message takes the place of the generated continuation, which is
    /// deleted unless the host already has it. A schedule the operator edited is
    /// their own message: it stays, first in order, and no longer waits. For a
    /// client's prompt that is so only while the prompt waits, see
    /// `queue_item_delayed_in`.
    /// Returns the configuration a deleted one was held for, by a session that
    /// has not confirmed it since its resume: its replacement is held for it too.
    pub(crate) fn supersede_continuation_in(&self, tx: &Transaction<'_>, session: &str) -> Result<Option<String>> {
        external_continuation::cancel_in(tx, self.owner_id(), Scope::Session(session), "superseded")?;
        self.replace_generated_in(tx, session)
    }

    /// The part of the operator's own queue: a client's continuation stays.
    fn replace_generated_in(&self, tx: &Transaction<'_>, session: &str) -> Result<Option<String>> {
        self.mark_continuation_in(tx, session)?;
        let held = tx
            .query_row(
                "SELECT q.required_config FROM session_dispatch_queue q
                 JOIN session_operations o ON o.owner_id=q.owner_id AND o.operation_id=q.operation_id
                 WHERE q.owner_id=?1 AND q.target_id=?2 AND q.state='waiting_config' AND o.digest=?3",
                params![self.owner_id(), session, CONTINUATION],
                |r| r.get(0),
            )
            .optional()?;
        self.delete_continuation_in(tx, session, true)?;
        // `state` is named for the trigger that announces a changed queue.
        tx.execute(
            "UPDATE session_dispatch_queue SET retry_after=0,state=state WHERE owner_id=?1 AND target_id=?2
             AND origin='operator' AND state IN ('queued','waiting_config') AND busy_refusals=0 AND retry_after>0",
            params![self.owner_id(), session],
        )?;
        // A refused one keeps the short delay alone.
        tx.execute(
            &format!(
                "UPDATE session_operations AS o SET digest=?3 WHERE owner_id=?1 AND child_id=?2
                 AND tool='operator_prompt' AND state IN ('queued','waiting_config') AND {KEPT_TIME}>0"
            ),
            params![self.owner_id(), session, TAKEN_OVER],
        )?;
        Ok(held)
    }

    /// The same for an external client's prompt, which waits in its own ledger
    /// and has no configuration gate there. A continuation held for one stays as
    /// that gate; once it is confirmed, `dispatch_operator_prompt_with_request`
    /// deletes it instead of sending it. What stays keeps its time: the prompt
    /// can still be withdrawn or fail before the limit resets.
    pub(crate) fn supersede_for_external_in(&self, tx: &Transaction<'_>, session: &str) -> Result<()> {
        external_continuation::cancel_in(tx, self.owner_id(), Scope::Session(session), "superseded")?;
        self.mark_continuation_in(tx, session)?;
        self.delete_continuation_in(tx, session, false)?;
        self.announce_schedule_in(tx, session)
    }

    /// A schedule reads as waiting for its time or not by whether a client's
    /// prompt waits behind it, so open windows hear when one comes or goes.
    pub(crate) fn announce_schedule_in(&self, conn: &Connection, session: &str) -> Result<()> {
        conn.execute(
            &format!(
                "UPDATE session_dispatch_queue AS q SET state=state WHERE owner_id=?1 AND target_id=?2
                 AND origin='operator' AND state IN ('queued','waiting_config')
                 AND ((busy_refusals=0 AND retry_after>unixepoch('subsec')*1000)
                     OR EXISTS(SELECT 1 FROM session_operations o WHERE o.owner_id=?1
                         AND o.operation_id=q.operation_id AND {KEPT_TIME}>unixepoch('subsec')*1000))"
            ),
            params![self.owner_id(), session],
        )?;
        Ok(())
    }

    fn mark_continuation_in(&self, tx: &Transaction<'_>, session: &str) -> Result<()> {
        tx.execute(
            &format!(
                "UPDATE session_operations SET digest=?3 WHERE owner_id=?1 AND operation_id IN (
                     SELECT q.operation_id FROM session_dispatch_queue q
                     JOIN session_operations o ON o.owner_id=q.owner_id AND o.operation_id=q.operation_id
                     WHERE q.owner_id=?1 AND q.target_id=?2 AND q.origin='operator' AND o.tool='operator_prompt'
                     AND q.state IN ('queued','waiting_config') AND {GENERATED})"
            ),
            params![self.owner_id(), session, CONTINUATION, Self::continuation_payload()?],
        )?;
        Ok(())
    }

    fn delete_continuation_in(&self, tx: &Transaction<'_>, session: &str, held: bool) -> Result<()> {
        // Generated text alone: no attachment, receipt or standalone link goes with it.
        tx.execute(
            "DELETE FROM session_dispatch_queue WHERE owner_id=?1 AND target_id=?2
             AND (state='queued' OR (?4 AND state='waiting_config')) AND operation_id IN (
                 SELECT operation_id FROM session_operations WHERE owner_id=?1 AND child_id=?2 AND digest=?3)",
            params![self.owner_id(), session, CONTINUATION, held],
        )?;
        tx.execute(
            "DELETE FROM session_operations WHERE owner_id=?1 AND child_id=?2 AND digest=?3 AND tool='operator_prompt'
             AND NOT EXISTS(SELECT 1 FROM session_dispatch_queue q WHERE q.owner_id=?1
                 AND q.operation_id=session_operations.operation_id)",
            params![self.owner_id(), session, CONTINUATION],
        )?;
        Ok(())
    }

    /// A prompt a client sent, not the continuation that waits for a reset.
    fn external_prompt_waits_in(&self, conn: &Connection, session: &str) -> Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM external_operations WHERE owner_id=?1 AND session_id=?2
             AND tool='session_prompt' AND state='queued' AND digest<>?3)",
            params![self.owner_id(), session, CONTINUATION],
            |r| r.get(0),
        )?)
    }

    /// Whether a queue row still waits for its time. The time of a schedule is
    /// not in the way of a client's prompt that waits behind it. It is passed
    /// over and not cleared: once that prompt is gone, the limit that set it is
    /// still there. A refusal's short delay holds in any case.
    pub(crate) fn queue_item_delayed_in(&self, conn: &Connection, target: &str, id: &str) -> Result<bool> {
        let (scheduled, refused): (bool, bool) = conn.query_row(
            &format!(
                "SELECT {KEPT_TIME}>unixepoch('subsec')*1000
                     OR (q.busy_refusals=0 AND q.retry_after>unixepoch('subsec')*1000),
                 q.busy_refusals>0 AND q.retry_after>unixepoch('subsec')*1000
                 FROM session_dispatch_queue q
                 JOIN session_operations o ON o.owner_id=q.owner_id AND o.operation_id=q.operation_id
                 WHERE q.owner_id=?1 AND q.target_id=?2 AND q.operation_id=?3"
            ),
            params![self.owner_id(), target, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(refused || (scheduled && !self.external_prompt_waits_in(conn, target)?))
    }

    /// A continuation the host gave back unsent is not tried again before a
    /// message that came while it was out. Another session's message also comes
    /// back this way, and says nothing about what a client continues.
    pub(crate) fn yield_continuation_in(&self, tx: &Transaction<'_>, session: &str) -> Result<()> {
        self.mark_continuation_in(tx, session)?;
        // A schedule the operator edited is not newer than itself.
        let newer: bool = tx.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM session_dispatch_queue q
             JOIN session_operations o ON o.owner_id=q.owner_id AND o.operation_id=q.operation_id
             WHERE q.owner_id=?1 AND q.target_id=?2 AND q.origin='operator' AND q.state IN ('queued','waiting_config')
             AND json_extract(q.input_origin,'$.kind')='operator' AND o.digest<>?3
             AND NOT (q.busy_refusals=0 AND q.retry_after>0) AND {KEPT_TIME}=0)"
            ),
            params![self.owner_id(), session, CONTINUATION],
            |r| r.get(0),
        )?;
        if newer {
            self.replace_generated_in(tx, session)?;
        } else if self.external_prompt_waits_in(tx, session)? {
            self.delete_continuation_in(tx, session, true)?;
        }
        Ok(())
    }

    fn continuation_payload() -> Result<String> {
        Ok(serde_json::to_string(&Self::continuation_prompt()?.stored)?)
    }

    fn continuation_prompt() -> Result<Checked> {
        crate::content::check(vec![serde_json::json!({
            "type":"text", "text":CONTINUE_TEXT
        })])
        .map_err(|_| anyhow::anyhow!("invalid continuation"))
    }

    pub fn schedule_continuation(&self, session: &str, event: i64, at_ms: i64) -> Result<()> {
        self.admit_independent_followup(
            session,
            &Self::continuation_prompt()?,
            None,
            None,
            None,
            Some((event, at_ms)),
        )?;
        Ok(())
    }

    pub(crate) fn admit_independent_followup(
        &self,
        session: &str,
        prompt: &Checked,
        key: Option<&crate::prompt_receipts::PromptRequestKey>,
        steering: Option<&Hub>,
        peer: Option<&crate::peer_messages::Admission<'_>>,
        continuation: Option<(i64, i64)>,
    ) -> Result<crate::prompt_receipts::PromptReceipt> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(peer) = peer {
            ensure!(session == peer.request.session_id && key.is_none(), "invalid_arguments");
            if let Some(receipt) = self.peer_message_admission_in(&tx, peer)? {
                return Ok(receipt);
            }
        }
        if let Some(receipt) = crate::prompt_receipts::lookup_in(&tx, self.owner_id(), session, key)? {
            return Ok(receipt);
        }
        let held = if peer.is_none() && continuation.is_none() {
            self.supersede_continuation_in(&tx, session)?
        } else {
            None
        };
        let id = self.insert_followup_in(&tx, session, prompt, continuation)?;
        if let Some(required) = held {
            self.hold_for_configuration_in(&tx, &id, &required)?;
        }
        if let Some(peer) = peer {
            self.bind_peer_message_in(&tx, peer, &id)?;
        }
        for (position, image) in prompt.images.iter().enumerate() {
            self.store_queued_attachment_in(&tx, image)?;
            tx.execute(
                "INSERT INTO prompt_queue_attachments(owner_id,operation_id,sha256,position) VALUES (?1,?2,?3,?4)",
                params![self.owner_id(), id, image.sha256, position as i64],
            )?;
        }
        if peer.is_none() {
            // Only a new operator follow-up may release an operator queue hold.
            tx.execute(
                "UPDATE sessions SET prompt_queue_held=CASE WHEN lifecycle='active' AND prompt_queue_held<>0 THEN 2 ELSE 0 END WHERE owner_id = ?1 AND id=?2",
                params![self.owner_id(), session],
            )?;
        }
        // Only the initial admission can steer. A replay after promptRequired
        // keeps its original queue receipt even if another turn has since begun.
        let handoff = if let Some(hub) = steering {
            self.prepare_steering_in(&tx, session, &id, hub, crate::steering::SteeringMode::WhenAvailable)?
                .map(|attempt| (attempt, hub))
        } else {
            None
        };
        let receipt = crate::prompt_receipts::PromptReceipt::Queued { queue_id: id };
        crate::prompt_receipts::record_in(&tx, self.owner_id(), session, key, &receipt)?;
        tx.commit()?;
        if let Some((attempt, hub)) = handoff
            && let Err(err) = attempt.deliver(self, &mut conn, session, hub)
        {
            // Acceptance is durable. The steering deadline retains an unresolved
            // attempt for operator recovery if recording the unsent result failed.
            tracing::warn!(session_id = session, error = %err, "steering settlement deferred");
        }
        Ok(receipt)
    }

    /// Keep the gate of a session still confirming its resumed configuration.
    fn hold_for_configuration_in(&self, tx: &Transaction<'_>, id: &str, required: &str) -> Result<()> {
        tx.execute(
            "UPDATE session_dispatch_queue SET state='waiting_config',required_config=?3
             WHERE owner_id=?1 AND operation_id=?2",
            params![self.owner_id(), id, required],
        )?;
        Ok(())
    }

    /// Whether the session takes a follow-up now, and a continuation of the
    /// failed turn of event `continuation.0` at the time beside it.
    pub(crate) fn ensure_followup_in(
        &self,
        tx: &Transaction<'_>,
        session: &str,
        continuation: Option<(i64, i64)>,
    ) -> Result<()> {
        let revoked: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions s JOIN hosts h ON h.owner_id=s.owner_id AND h.id=s.host_id WHERE s.owner_id = ?1 AND s.id=?2 AND h.revoked_at IS NOT NULL)",params![self.owner_id(),session],|r|r.get(0))?;
        ensure!(!revoked, "host_revoked");
        let eligible: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.owner_id = ?1 AND s.id=?2
             AND s.lifecycle IN ('active','parked') AND s.close_requested=0 AND s.configuration_error IS NULL
             AND NOT EXISTS(SELECT 1 FROM purged_hats p WHERE p.owner_id = ?1 AND p.hat_id=s.hat_id))",
            params![self.owner_id(), session],
            |r| r.get(0),
        )?;
        ensure!(eligible, "queue_unavailable");
        // Bind the schedule to the latest failed turn under the queue writer lock.
        // Another window may already have continued or scheduled this session.
        if let Some((event, at_ms)) = continuation {
            let current: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN events e ON e.owner_id=s.owner_id AND e.session_id=s.id
                 WHERE s.owner_id=?1 AND s.id=?2 AND s.open_turn_id IS NULL
                 AND e.event_id=?3 AND e.applied=1 AND e.kind='turn_ended' AND json_extract(e.body,'$.outcome')='failed'
                 AND ?4 > unixepoch('subsec')*1000 AND ?4 <= 253402300799999
                 AND NOT EXISTS(SELECT 1 FROM events n WHERE n.owner_id=?1 AND n.session_id=?2 AND n.event_id>?3
                     AND n.applied=1 AND n.kind IN ('user_turn','turn_started','turn_ended','hat_reassigned'))
                 AND NOT EXISTS(SELECT 1 FROM session_dispatch_queue q WHERE q.owner_id=?1 AND q.target_id=?2
                     AND q.state IN ('queued','waiting_config','awaiting_reconciliation','steering','uncertain'))
                 AND NOT EXISTS(SELECT 1 FROM external_operations x WHERE x.owner_id=?1 AND x.session_id=?2
                     AND x.tool='session_prompt' AND x.state='queued'))",
                params![self.owner_id(), session, event, at_ms],
                |r| r.get(0),
            )?;
            ensure!(current, "continuation_unavailable");
        }
        Ok(())
    }

    pub(crate) fn insert_followup_in(
        &self,
        tx: &Transaction<'_>,
        session: &str,
        prompt: &Checked,
        continuation: Option<(i64, i64)>,
    ) -> Result<String> {
        self.ensure_followup_in(tx, session, continuation)?;
        let payload = serde_json::to_string(&prompt.stored)?;
        let image_bytes = prompt.images.iter().map(|i| i.bytes.len() as i64).sum::<i64>();
        bounds(tx, self.owner_id(), session, "", payload.len() as i64, image_bytes)?;
        let id = uuid::Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO session_operations(owner_id,caller_id,operation_key,operation_id,digest,tool,child_id,state)
             VALUES (?1,?2,?3,?3,?4,'operator_prompt',?2,'queued')",
            params![
                self.owner_id(),
                session,
                id,
                if continuation.is_some() { CONTINUATION } else { "" }
            ],
        )?;
        // Operator input has no delegation grant. The current configuration is
        // retained only for the existing automatic-resume confirmation gate.
        let mut config = crate::store::stored_config(tx.query_row(
            "SELECT model,mode,config_axes FROM sessions WHERE owner_id = ?1 AND id=?2",
            params![self.owner_id(), session],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)?;
        config.protocol = crate::background::requested_protocol(tx, self.owner_id(), session)?;
        let config = serde_json::to_string(&config)?;
        tx.execute(
            "INSERT INTO session_dispatch_queue(owner_id,operation_id,source_id,target_id,accepted_revision,payload,required_config,origin,image_bytes,retry_after)
             VALUES (?1,?2,?3,?3,0,?4,?5,'operator',?6,?7)", params![self.owner_id(),id,session,payload,config,image_bytes,continuation.map_or(0, |(_, at)| at)],
        )?;
        Ok(id)
    }

    pub fn operator_prompt_queue(&self, session: &str) -> Result<Vec<QueuedPrompt>> {
        let conn = self.conn();
        let released = self.external_prompt_waits_in(&conn, session)?;
        let mut stmt = conn.prepare(&format!(
            "SELECT q.operation_id,q.payload,q.state,o.code,
             q.source_id=q.target_id AND json_extract(q.input_origin,'$.kind') IN ('operator','scheduled')
             AND o.tool='operator_prompt' AND o.state='failed' AND o.turn_id IS NULL AND o.request_id IS NULL,
             CASE WHEN q.busy_refusals=0 AND q.retry_after>unixepoch('subsec')*1000
               THEN strftime('%Y-%m-%d %H:%M:%S UTC', q.retry_after/1000.0, 'unixepoch')
               WHEN {KEPT_TIME}>unixepoch('subsec')*1000
               THEN strftime('%Y-%m-%d %H:%M:%S UTC', {KEPT_TIME}/1000.0, 'unixepoch') END
             FROM session_dispatch_queue q
             JOIN session_operations o ON o.owner_id = ?1 AND o.operation_id=q.operation_id
             WHERE q.owner_id = ?1 AND q.target_id=?2 AND q.origin='operator'
             AND q.state IN ('queued','waiting_config','awaiting_reconciliation','steering','uncertain','failed') ORDER BY q.position",
        ))?;
        let raw = stmt
            .query_map(params![self.owner_id(), session], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, bool>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raw.into_iter()
            .map(|(id, payload, state, code, unsent_operator, scheduled)| {
                Ok(QueuedPrompt {
                    id,
                    content: serde_json::from_str(&payload)?,
                    reason: match state.as_str() {
                        "uncertain" => Some(
                            "The host could not confirm steering delivery. Check the transcript before resending."
                                .into(),
                        ),
                        "failed" => Some(failure_reason(code.as_deref().unwrap_or("failed"))),
                        _ => scheduled.filter(|_| !released).map(|at| format!("Scheduled for {at}.")),
                    },
                    state: match state.as_str() {
                        "awaiting_reconciliation" | "steering" => "delivering",
                        "uncertain" => "uncertain",
                        "failed" => "failed",
                        _ => "queued",
                    }
                    .into(),
                    retryable: (state == "failed" && unsent_operator && retryable_failure(code.as_deref()))
                        .then_some(true),
                    external_client: None,
                })
            })
            .chain(
                self.queued_external_continuations_in(&conn, session)?
                    .into_iter()
                    .map(Ok),
            )
            .collect()
    }

    /// Requeue the original payload and its attachments, only if no delivery
    /// attempt was assigned. Concurrent requests compete for one failed row.
    pub(crate) fn retry_operator_prompt(&self, session: &str, id: &str, hub: &Hub) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let item: Option<(i64, i64, Option<String>)> = tx.query_row(
            "SELECT length(CAST(q.payload AS BLOB)),q.image_bytes,o.code
             FROM session_dispatch_queue q JOIN session_operations o ON o.owner_id = q.owner_id AND o.operation_id=q.operation_id
             WHERE q.owner_id = ?1 AND q.target_id=?2 AND q.operation_id=?3 AND q.origin='operator'
             AND q.state='failed' AND q.source_id=q.target_id AND json_extract(q.input_origin,'$.kind') IN ('operator','scheduled')
             AND o.tool='operator_prompt' AND o.state='failed' AND o.turn_id IS NULL AND o.request_id IS NULL",
            params![self.owner_id(), session, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?;
        let (bytes, attachment_bytes, code) = item.context("queue_retry_unavailable")?;
        ensure!(retryable_failure(code.as_deref()), "queue_retry_unavailable");
        let host: Option<String> = tx.query_row(
             "SELECT s.host_id FROM sessions s JOIN hosts h ON h.owner_id = s.owner_id AND h.id=s.host_id
             WHERE s.owner_id = ?1 AND s.id=?2 AND s.lifecycle='active' AND s.close_requested=0
             AND s.presumed_parked=0 AND s.configuration_error IS NULL AND s.prompt_queue_held=0 AND h.revoked_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM purged_hats p WHERE p.owner_id = s.owner_id AND p.hat_id=s.hat_id)",
            params![self.owner_id(), session],
            |r| r.get(0),
        ).optional()?;
        let host = host.context("queue_retry_session_unavailable")?;
        ensure!(hub.is_ready(&host), "host_offline");
        let held = self.supersede_continuation_in(&tx, session)?;
        bounds(&tx, self.owner_id(), session, id, bytes, attachment_bytes)?;
        // Retried by the operator, a failed continuation is their message.
        tx.execute(
            &format!(
                "UPDATE session_operations AS o SET state='queued',code=NULL,
                 digest=CASE WHEN digest=?3 OR {KEPT_TIME}>0 THEN ?4 ELSE digest END
                 WHERE owner_id = ?1 AND operation_id=?2"
            ),
            params![self.owner_id(), id, CONTINUATION, TAKEN_OVER],
        )?;
        tx.execute(
            "UPDATE session_dispatch_queue SET state='queued',failed_at=NULL,busy_refusals=0,retry_after=0
             WHERE owner_id = ?1 AND operation_id=?2",
            params![self.owner_id(), id],
        )?;
        if let Some(required) = held {
            self.hold_for_configuration_in(&tx, id, &required)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn edit_operator_prompt(&self, session: &str, id: &str, text: &str) -> Result<()> {
        ensure!(text.len() <= MAX_TEXT_TOTAL, "content_too_large");
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let old: Option<(String,i64)> = tx.query_row(
            "SELECT payload,image_bytes FROM session_dispatch_queue WHERE owner_id = ?1 AND target_id=?2 AND operation_id=?3
             AND origin='operator' AND state IN ('queued','waiting_config')",
            params![self.owner_id(),session,id], |r|Ok((r.get(0)?,r.get(1)?)),
        ).optional()?;
        let (old, image_bytes) = old.context("queue_item_unavailable")?;
        let blocks: Vec<StoredBlock> = serde_json::from_str(&old)?;
        let mut content = vec![StoredBlock::Text { text: text.into() }];
        content.extend(
            blocks
                .into_iter()
                .filter(|b| matches!(b, StoredBlock::Image { .. } | StoredBlock::File { .. })),
        );
        ensure!(!text.trim().is_empty() || content.len() > 1, "empty_prompt");
        self.mark_continuation_in(&tx, session)?;
        let payload = serde_json::to_string(&content)?;
        bounds(&tx, self.owner_id(), session, id, payload.len() as i64, image_bytes)?;
        tx.execute(
            "UPDATE session_dispatch_queue SET payload=?4,input_origin=json_object('kind','operator') WHERE owner_id = ?1 AND target_id=?2 AND operation_id=?3",
            params![self.owner_id(), session, id, payload],
        )?;
        // Edited, a scheduled continuation is the operator's own message, also
        // when its words are the generated ones again. An unmarked row still
        // scheduled is one that an older collector let them edit before.
        tx.execute(
            "UPDATE session_operations SET digest=?4 WHERE owner_id=?1 AND operation_id=?2
             AND (digest=?3 OR (digest='' AND EXISTS(SELECT 1 FROM session_dispatch_queue q WHERE q.owner_id=?1
                 AND q.operation_id=?2 AND q.busy_refusals=0 AND q.retry_after>0)))",
            params![self.owner_id(), id, CONTINUATION, TAKEN_OVER],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn remove_operator_prompt(&self, session: &str, id: &str) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let images = hashes(&tx, self.owner_id(), id)?;
        let changed=tx.execute(
            "DELETE FROM session_dispatch_queue WHERE owner_id = ?1 AND target_id=?2 AND operation_id=?3 AND origin='operator'
             AND state IN ('queued','waiting_config','failed','uncertain')",params![self.owner_id(),session,id],
        )?;
        if changed == 0 {
            let scope = Scope::Item { session, id };
            let cancelled = external_continuation::cancel_in(&tx, self.owner_id(), scope, "operator_cancelled")?;
            tx.commit()?;
            return Ok(cancelled > 0);
        }
        self.cancel_standalone_prompt_in(&tx, session, id)?;
        tx.execute("DELETE FROM session_operations WHERE owner_id = ?1 AND caller_id=?2 AND operation_id=?3 AND tool='operator_prompt'",params![self.owner_id(),session,id])?;
        let dropped = crate::store::drop_unreferenced(&tx, self.owner_id(), &images)?;
        tx.commit()?;
        self.remove_files(&conn, &dropped);
        Ok(true)
    }

    /// A self-source operator row uses owner/session authority; family rows
    /// retain the existing family/grant checks. Callers select a stored head.
    pub(crate) fn queue_transfer_in(
        &self,
        tx: &Transaction<'_>,
        source: &str,
        target: &str,
        revision: i64,
        operator: bool,
    ) -> Result<bool> {
        if self.operator_queue_fenced_in(tx, target)? {
            return Ok(false);
        }
        let held: bool = tx.query_row(
            "SELECT prompt_queue_held FROM sessions WHERE owner_id = ?1 AND id=?2",
            params![self.owner_id(), target],
            |r| r.get(0),
        )?;
        if held {
            return Ok(false);
        }
        if operator {
            return Ok(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.owner_id = ?1 AND s.id=?2
                 AND s.close_requested=0 AND s.presumed_parked=0 AND (s.lifecycle IN ('active','parked') OR (s.lifecycle='starting' AND s.delegated_child=0 AND EXISTS(SELECT 1 FROM session_attach_evidence e WHERE e.owner_id=?1 AND e.session_id=s.id AND e.launch_sent=0))) AND s.prompt_queue_held=0
                 AND s.configuration_error IS NULL
                 AND NOT EXISTS(SELECT 1 FROM hosts h WHERE h.owner_id = ?1 AND h.id=s.host_id AND h.revoked_at IS NOT NULL)
                 AND NOT EXISTS(SELECT 1 FROM purged_hats h WHERE h.owner_id = ?1 AND h.hat_id=s.hat_id)
                 AND EXISTS(SELECT 1 FROM session_dispatch_queue q WHERE q.owner_id = ?1 AND q.target_id=?2
                     AND q.origin='operator' AND q.state IN ('queued','waiting_config')))",
                params![self.owner_id(), target],
                |r| r.get(0),
            )?);
        }
        self.transfer_in(tx, source, target, revision)
    }

    pub(crate) fn operator_dispatch_id(&self, session: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT operation_id FROM session_dispatch_queue WHERE owner_id = ?1 AND target_id=?2
            AND state IN ('queued','waiting_config') ORDER BY position LIMIT 1",
                params![self.owner_id(), session],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Only an operator FIFO head with no open request can be prepared.
    pub fn operator_dispatch_ready(&self, session: &str) -> Result<bool> {
        let conn = self.conn();
        let ready: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.owner_id = ?1 AND s.id=?2 AND s.lifecycle='active'
             AND s.open_turn_id IS NULL AND COALESCE(s.activity,'idle') NOT IN ('blocked','running') AND s.close_requested=0
             AND s.configuration_error IS NULL AND s.presumed_parked=0 AND s.prompt_queue_held=0
             AND NOT EXISTS(SELECT 1 FROM hosts h WHERE h.owner_id = ?1 AND h.id=s.host_id AND h.revoked_at IS NOT NULL)
             AND NOT EXISTS(SELECT 1 FROM session_dispatch_queue q WHERE q.owner_id = ?1 AND q.target_id=?2 AND q.origin='operator' AND q.state IN ('awaiting_reconciliation','steering'))
             AND NOT EXISTS(SELECT 1 FROM pending p WHERE p.owner_id = ?1 AND p.session_id=?2 AND p.state='open')
             AND (SELECT origin FROM session_dispatch_queue q WHERE q.owner_id = ?1 AND q.target_id=?2
                 AND q.state IN ('queued','waiting_config') ORDER BY position LIMIT 1)='operator')",
            params![self.owner_id(), session],
            |r| r.get(0),
        )?;
        Ok(ready && !self.queue_head_delayed(&conn, session)?)
    }

    /// Allocation and final handoff share the writer gate. No retry follows a
    /// successful handoff: host facts settle the immutable request/turn mapping.
    pub fn dispatch_operator_prompt(
        &self,
        session: &str,
        hub: &Hub,
        startup: &mut Option<hennery_proto::plugin::StartupRecord>,
        catalog: Option<&hennery_proto::delegation_host::HostCatalog>,
    ) -> Result<bool> {
        let request = startup
            .as_ref()
            .map(|record| record.request_id.clone())
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        self.dispatch_operator_prompt_with_request(session, hub, startup, catalog, &request)
    }

    /// The worker allocates this attempt's request before fetching startup
    /// context, so the context and host correlation name the same attempt.
    pub fn dispatch_operator_prompt_with_request(
        &self,
        session: &str,
        hub: &Hub,
        startup: &mut Option<hennery_proto::plugin::StartupRecord>,
        catalog: Option<&hennery_proto::delegation_host::HostCatalog>,
        request: &str,
    ) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if self.operator_queue_fenced_in(&tx, session)? {
            return Ok(false);
        }
        let head: Option<(String, String, String, String, bool)> = tx
            .query_row(
                "SELECT q.operation_id,q.payload,s.host_id,q.state,
             s.lifecycle='active' AND s.open_turn_id IS NULL AND COALESCE(s.activity,'idle') NOT IN ('blocked','running')
             AND s.close_requested=0 AND s.presumed_parked=0 AND s.configuration_error IS NULL AND s.prompt_queue_held=0
             AND NOT EXISTS(SELECT 1 FROM hosts h WHERE h.owner_id = ?1 AND h.id=s.host_id AND h.revoked_at IS NOT NULL)
             AND NOT EXISTS(SELECT 1 FROM pending p WHERE p.owner_id = ?1 AND p.session_id=s.id AND p.state='open')
             AND NOT EXISTS(SELECT 1 FROM purged_hats h WHERE h.owner_id = ?1 AND h.hat_id=s.hat_id)
             FROM session_dispatch_queue q JOIN sessions s ON s.owner_id = ?1 AND s.id=q.target_id
             WHERE q.owner_id = ?1 AND q.target_id=?2 AND q.state IN ('queued','waiting_config')
             ORDER BY q.position LIMIT 1",
                params![self.owner_id(), session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((id, payload, host, queue_state, eligible)) = head else {
            return Ok(false);
        };
        let operator: bool = tx.query_row(
            "SELECT origin='operator' FROM session_dispatch_queue WHERE owner_id = ?1 AND operation_id=?2",
            params![self.owner_id(), id],
            |r| r.get(0),
        )?;
        if !operator || !eligible || !hub.is_ready(&host) || self.queue_item_delayed_in(&tx, session, &id)? {
            return Ok(false);
        }
        // A resumed adapter confirms the requested configuration before the
        // first queued prompt. Already attached ordinary prompts need no new
        // adapter capability or model catalog probe.
        let configured_work: bool = id == session && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND session_id=?2 AND launch_config IS NOT NULL)",
            params![self.owner_id(),session], |r| r.get(0),
        )?;
        let mut fence = None;
        if configured_work || queue_state == "waiting_config" {
            if !configured_work && catalog.is_none() {
                return Ok(false);
            }
            let evidence:Option<(i64,String,String)>=tx.query_row(
                "SELECT e.attach_generation,e.evidence,q.required_config FROM session_attach_evidence e JOIN session_dispatch_queue q
                 ON q.owner_id = ?1 AND q.operation_id=?2 WHERE e.owner_id = ?1 AND e.session_id=?3 AND e.evidence IS NOT NULL",
                params![self.owner_id(),id,session],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
            ).optional()?;
            let Some((generation, evidence, required)) = evidence else {
                return Ok(false);
            };
            let evidence: hennery_proto::delegation_host::ConfigEvidence = serde_json::from_str(&evidence)?;
            let required: hennery_proto::frames::SessionConfig = serde_json::from_str(&required)?;
            let confirmed = if required == hennery_proto::frames::SessionConfig::default() {
                // With no requested settings, attachment evidence is enough,
                // as on an ordinary operator resume; delegated checks stay strict.
                evidence.attach_generation == u64::try_from(generation)? && evidence.config_revision > 0
            } else {
                // Operator resume reapplies the saved settings. Startup
                // catalogs may omit model-dependent options; the loaded
                // adapter's complete read-back is the release proof.
                evidence.attach_generation == u64::try_from(generation)?
                    && evidence.config_revision > 0
                    && evidence.completeness == hennery_proto::delegation_host::ConfigCompleteness::Complete
                    && required
                        .model
                        .as_ref()
                        .is_none_or(|v| evidence.actual.model.as_ref() == Some(v))
                    && required
                        .mode
                        .as_ref()
                        .is_none_or(|v| evidence.actual.mode.as_ref() == Some(v))
                    && required
                        .axes
                        .iter()
                        .all(|(key, value)| evidence.actual.axes.get(key) == Some(value))
            };
            if !confirmed {
                return Ok(false);
            };
            if configured_work {
                fence = Some(hennery_proto::delegation_host::PromptFence {
                    attach_generation: u64::try_from(generation)?,
                    config_revision: evidence.config_revision,
                });
            }
        }
        // Known before its first refusal, which would make an unmarked one
        // look like an ordinary message.
        self.mark_continuation_in(&tx, session)?;
        let generated: bool = tx.query_row(
            "SELECT digest=?3 FROM session_operations WHERE owner_id=?1 AND operation_id=?2",
            params![self.owner_id(), id, CONTINUATION],
            |r| r.get(0),
        )?;
        if generated && self.external_prompt_waits_in(&tx, session)? {
            // It was kept only as that prompt's configuration gate, now open.
            self.supersede_continuation_in(&tx, session)?;
            tx.commit()?;
            return Ok(false);
        }
        let Some(input_origin) = self.independent_origin_in(&tx, session, &id)? else {
            tx.commit()?;
            return Ok(false);
        };
        let stored: Vec<StoredBlock> = serde_json::from_str(&payload)?;
        let Some(sent) = self.queued_content(
            &stored,
            hub.has_capability(&host, Capability::Images),
            hub.has_capability(&host, Capability::Files),
        )?
        else {
            self.fail_operator_item_in(&tx, &id, "image_unavailable")?;
            tx.commit()?;
            return Ok(false);
        };
        let turn = uuid::Uuid::now_v7().to_string();
        tx.execute(
            "UPDATE sessions SET open_turn_id=?3 WHERE owner_id = ?1 AND id=?2",
            params![self.owner_id(), session, turn],
        )?;
        crate::startup::prepare_in(self, &tx, session, &turn, startup)?;
        let mut content = stored
            .iter()
            .map(serde_json::to_value)
            .collect::<serde_json::Result<Vec<_>>>()?;
        if let Some(record) = startup.as_ref() {
            content.insert(
                0,
                serde_json::to_value(StoredBlock::PluginContext {
                    startup: record.clone(),
                })?,
            );
        }
        tx.execute(
            "INSERT INTO turns(owner_id,session_id,turn_id,content,created_at,operator_queued,input_origin) VALUES (?1,?2,?3,?4,?5,1,?6)",
            params![self.owner_id(), session, turn, serde_json::to_string(&content)?, now(),serde_json::to_string(&input_origin)?],
        )?;
        crate::store::link_turn_attachments(&tx, self.owner_id(), &turn, &content)?;
        tx.execute("UPDATE session_operations SET state='awaiting_reconciliation',turn_id=?3,request_id=?4 WHERE owner_id = ?1 AND operation_id=?2",params![self.owner_id(),id,turn,request])?;
        tx.execute(
            "UPDATE session_dispatch_queue SET state='awaiting_reconciliation' WHERE owner_id = ?1 AND operation_id=?2",
            params![self.owner_id(), id],
        )?;
        tx.commit()?;
        let plugin_context = startup.as_ref().and_then(|s| s.block.clone());
        let frame = if let Some(expected) = fence {
            CollectorFrame::DelegatedPrompt {
                request_id: request.into(),
                session_id: session.into(),
                turn_id: turn.clone(),
                content: sent,
                expected,
                plugin_context,
            }
        } else {
            CollectorFrame::Prompt {
                request_id: request.into(),
                session_id: session.into(),
                turn_id: turn.clone(),
                content: sent,
                plugin_context,
            }
        };
        if !hub.notify(&host, frame) {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE sessions SET open_turn_id=NULL WHERE owner_id = ?1 AND id=?2 AND open_turn_id=?3",
                params![self.owner_id(), session, turn],
            )?;
            tx.execute(
                "DELETE FROM turns WHERE owner_id = ?1 AND turn_id=?2 AND state='sent'",
                params![self.owner_id(), turn],
            )?;
            tx.execute("UPDATE session_operations SET state='queued',turn_id=NULL,request_id=NULL WHERE owner_id = ?1 AND operation_id=?2",params![self.owner_id(),id])?;
            tx.execute(
                "UPDATE session_dispatch_queue SET state='queued' WHERE owner_id = ?1 AND operation_id=?2",
                params![self.owner_id(), id],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        Ok(true)
    }

    pub(crate) fn fail_operator_queue_in(&self, tx: &Transaction<'_>, session: &str, code: &str) -> Result<()> {
        tx.execute(
            "UPDATE session_dispatch_queue SET steering_failure=COALESCE(steering_failure,?3)
             WHERE owner_id = ?1 AND target_id=?2 AND state IN ('steering','uncertain')",
            params![self.owner_id(), session, code],
        )?;
        tx.execute("UPDATE session_operations SET state='failed',code=?3 WHERE owner_id = ?1 AND child_id=?2 AND tool='operator_prompt' AND state IN ('queued','waiting_config')",params![self.owner_id(),session,code])?;
        tx.execute("UPDATE session_dispatch_queue SET state='failed' WHERE owner_id = ?1 AND target_id=?2 AND origin='operator' AND state IN ('queued','waiting_config')",params![self.owner_id(),session])?;
        Ok(())
    }

    pub(crate) fn operator_queue_fenced_in(&self, tx: &Transaction<'_>, session: &str) -> Result<bool> {
        Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM session_dispatch_queue WHERE owner_id = ?1 AND target_id=?2 AND origin='operator' AND state IN ('awaiting_reconciliation','steering'))",params![self.owner_id(),session],|r|r.get(0))?)
    }

    pub(crate) fn fail_operator_item_in(&self, tx: &Transaction<'_>, id: &str, code: &str) -> Result<()> {
        tx.execute("UPDATE session_operations SET state='failed',code=?3 WHERE owner_id = ?1 AND operation_id=?2 AND tool='operator_prompt' AND state IN ('queued','waiting_config','awaiting_reconciliation')",params![self.owner_id(),id,code])?;
        tx.execute("UPDATE session_dispatch_queue SET state='failed' WHERE owner_id = ?1 AND operation_id=?2 AND origin='operator' AND state IN ('queued','waiting_config','awaiting_reconciliation')",params![self.owner_id(),id])?;
        Ok(())
    }

    pub(crate) fn fail_unavailable_operator_queue(&self, session: &str, code: &str) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        self.fail_operator_queue_in(&tx, session, code)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn expire_operator_prompts(&self, now: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let ids = {
            let mut stmt=tx.prepare("SELECT operation_id,target_id FROM session_dispatch_queue WHERE owner_id = ?1 AND origin='operator' AND state='failed' AND failed_at<=?2 ORDER BY position LIMIT 128")?;
            stmt.query_map(params![self.owner_id(), now - 7 * 24 * 60 * 60], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut images = BTreeSet::new();
        for (id, session) in ids {
            images.extend(hashes(&tx, self.owner_id(), &id)?);
            tx.execute("DELETE FROM session_dispatch_queue WHERE owner_id = ?1 AND operation_id=?2 AND origin='operator' AND state='failed'",params![self.owner_id(),id])?;
            tx.execute("DELETE FROM session_operations WHERE owner_id = ?1 AND caller_id=?2 AND operation_id=?3 AND tool='operator_prompt'",params![self.owner_id(),session,id])?;
        }
        let dropped = crate::store::drop_unreferenced(&tx, self.owner_id(), &images)?;
        tx.commit()?;
        self.remove_files(&conn, &dropped);
        Ok(())
    }

    pub fn reject_operator_prompt(&self, host: &str, request: &str, code: &str) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row:Option<(String,String,String)>=tx.query_row(
            "SELECT o.operation_id,o.child_id,o.turn_id FROM session_operations o JOIN sessions s ON s.owner_id = ?1 AND s.id=o.child_id
             WHERE o.owner_id = ?1 AND o.tool='operator_prompt' AND o.request_id=?2 AND s.host_id=?3
             AND o.state='awaiting_reconciliation' AND o.turn_id IS NOT NULL",params![self.owner_id(),request,host],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        ).optional()?;
        let Some((operation, session, turn)) = row else {
            return Ok(false);
        };
        tx.execute(
            "UPDATE turns SET state='not_delivered' WHERE owner_id = ?1 AND turn_id=?2 AND state='sent'",
            params![self.owner_id(), turn],
        )?;
        tx.execute(
            "UPDATE sessions SET open_turn_id=NULL WHERE owner_id = ?1 AND id=?2 AND open_turn_id=?3",
            params![self.owner_id(), session, turn],
        )?;
        if code == "turn_in_progress" {
            // It went before its time, ahead of a client's prompt that may still go away.
            tx.execute(
                "UPDATE session_operations SET digest=?3||':'||q.retry_after FROM session_dispatch_queue q
                 WHERE session_operations.owner_id=?1 AND session_operations.operation_id=?2
                 AND q.owner_id=?1 AND q.operation_id=?2 AND session_operations.digest<>?4
                 AND q.busy_refusals=0 AND q.retry_after>unixepoch('subsec')*1000",
                params![self.owner_id(), operation, TAKEN_OVER, CONTINUATION],
            )?;
            tx.execute(
                "UPDATE session_dispatch_queue SET state='queued',busy_refusals=MIN(busy_refusals+1,5),
                 retry_after=CAST(round(unixepoch('subsec')*1000) AS INTEGER)+1000*MIN(1 << MIN(busy_refusals,4),10)
                 WHERE owner_id = ?1 AND operation_id=?2 AND origin='operator'",
                params![self.owner_id(), operation],
            )?;
            tx.execute(
                "UPDATE session_operations SET state='queued',turn_id=NULL,request_id=NULL,code=NULL WHERE owner_id = ?1 AND operation_id=?2",
                params![self.owner_id(), operation],
            )?;
            // This explicit refusal proves no adapter admission. Unlike a
            // disconnected delivery, the unsent turn and image links can go.
            tx.execute(
                "DELETE FROM turns WHERE owner_id = ?1 AND turn_id=?2 AND state='not_delivered'",
                params![self.owner_id(), turn],
            )?;
            self.yield_continuation_in(&tx, &session)?;
        } else {
            self.fail_operator_item_in(&tx, &operation, code)?;
            self.fail_operator_queue_in(&tx, &session, code)?;
        }
        self.settle_delegation_in(&tx)?;
        tx.commit()?;
        Ok(true)
    }

    /// Durable dirtiness includes lifecycle triggers and reconciliation, so a
    /// crash between commit and publish is repaired by the next worker tick.
    pub fn flush_prompt_queue_changes(&self, hub: &Hub) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let ids = {
            let mut stmt=tx.prepare("SELECT id FROM sessions WHERE owner_id = ?1 AND prompt_queue_dirty=1 AND lifecycle<>'deleted' ORDER BY id LIMIT 128")?;
            stmt.query_map([self.owner_id()], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut events = Vec::new();
        for id in ids {
            events.push(crate::store::collector_event(
                &tx,
                self.owner_id(),
                &id,
                "queue_changed",
                serde_json::json!({}),
                &now(),
            )?);
            tx.execute(
                "UPDATE sessions SET prompt_queue_dirty=0 WHERE owner_id = ?1 AND id=?2",
                params![self.owner_id(), id],
            )?;
        }
        tx.commit()?;
        drop(conn);
        for event in events {
            hub.publish(event);
        }
        Ok(())
    }
}
