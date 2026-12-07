//! Standalone launches reuse independent dispatch, never family ownership.
use crate::{delegation::SessionToolContext, store::Store};
use anyhow::{Result, ensure};
use hennery_gateway::identity::SessionIdentity;
use hennery_proto::{
    delegation::{OperationReceipt, OperationState},
    plugin::InputOrigin,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

impl Store {
    pub(crate) fn standalone_retry_in(
        &self,
        tx: &Transaction<'_>,
        caller: &SessionToolContext,
        key: &str,
        digest: &str,
    ) -> Result<Option<OperationReceipt>> {
        let existing: Option<(String, bool)> = tx.query_row("SELECT n.digest,EXISTS(SELECT 1 FROM sessions s WHERE s.owner_id = ?1 AND s.id=n.target_id AND s.hat_id=?4 AND s.lifecycle<>'deleted') FROM standalone_starts n WHERE n.owner_id = ?1 AND n.source_id=?2 AND n.operation_key=?3",params![self.owner_id(),caller.session_id(),key,caller.hat_id()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if let Some((stored, visible)) = existing {
            ensure!(stored == digest, "operation_conflict");
            ensure!(visible, "not_found");
            return self.receipt_in(tx, caller.session_id(), key);
        }
        let collision: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM session_operations WHERE owner_id = ?1 AND caller_id=?2 AND operation_key=?3)",
            params![self.owner_id(), caller.session_id(), key],
            |r| r.get(0),
        )?;
        if collision {
            // Deleting the target scrubs its identifier but retains this
            // caller's native receipt. An identical retry must never recreate it.
            if let Some(receipt) = self.receipt_in(tx, caller.session_id(), key)?
                && receipt.child_id.is_none()
                && matches!(&receipt.state, OperationState::Failed { code } if code == "gone")
            {
                return self.retry_in(tx, caller, key, digest);
            }
            anyhow::bail!("operation_conflict");
        }
        Ok(None)
    }
    pub(crate) fn standalone_retry(
        &self,
        identity: &SessionIdentity,
        revision: i64,
        key: &str,
        digest: &str,
    ) -> Result<Option<Value>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let caller = self
            .session_tool_context_in(&tx, identity, revision, true)?
            .ok_or_else(|| anyhow::anyhow!("not_found"))?;
        Ok(self
            .standalone_retry_in(&tx, &caller, key, digest)?
            .map(creation_receipt))
    }
    pub(crate) fn standalone_status(&self, identity: &SessionIdentity, revision: i64, key: &str) -> Result<Value> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let caller = self
            .session_tool_context_in(&tx, identity, revision, true)?
            .ok_or_else(|| anyhow::anyhow!("not_found"))?;
        let digest: String=tx.query_row("SELECT n.digest FROM standalone_starts n JOIN sessions s ON s.owner_id = ?1 AND s.id=n.target_id WHERE n.owner_id = ?1 AND n.source_id=?2 AND n.operation_key=?3 AND s.hat_id=?4 AND s.lifecycle<>'deleted'",params![self.owner_id(),caller.session_id(),key,caller.hat_id()],|r|r.get(0)).optional()?.ok_or_else(||anyhow::anyhow!("not_found"))?;
        Ok(creation_receipt(
            self.standalone_retry_in(&tx, &caller, key, &digest)?
                .ok_or_else(|| anyhow::anyhow!("not_found"))?,
        ))
    }
    pub(crate) fn bind_standalone_in(
        &self,
        tx: &Transaction<'_>,
        caller: &SessionToolContext,
        key: &str,
        digest: &str,
        target: &str,
        operation: &str,
    ) -> Result<()> {
        // A newly created peer must not renew the creation budget merely by
        // becoming another coordinator. Only a real operator turn resets it.
        let epoch:i64=tx.query_row("SELECT coalesce(max(e.event_id),0) FROM events e JOIN sessions s ON s.owner_id = ?1 AND s.id=e.session_id WHERE e.owner_id = ?1 AND s.hat_id=?2 AND e.kind='user_turn' AND e.applied=1 AND coalesce(json_extract(e.body,'$.origin.kind'),'operator')='operator'",params![self.owner_id(),caller.hat_id()],|r|r.get(0))?;
        let used: i64 = tx.query_row(
            "SELECT count(*) FROM standalone_starts WHERE owner_id = ?1 AND hat_id=?2 AND epoch=?3",
            params![self.owner_id(), caller.hat_id(), epoch],
            |r| r.get(0),
        )?;
        ensure!(
            used < i64::from(self.delegation_limits_in(tx)?.starts_per_operator_epoch),
            "start_budget"
        );
        tx.execute("INSERT INTO standalone_starts(owner_id,source_id,operation_key,target_id,operation_id,hat_id,revision,digest,epoch) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![self.owner_id(),caller.session_id(),key,target,operation,caller.hat_id(),caller.grant_revision(),digest,epoch])?;
        let text: String = tx.query_row(
            "SELECT payload FROM session_dispatch_queue WHERE owner_id = ?1 AND operation_id=?2",
            params![self.owner_id(), operation],
            |r| r.get(0),
        )?;
        let message = format!(
            "Hennery session role: independent operator session. The creating peer is a collaborator and has no parent role.\n\
             Initial task from peer session {} (agent input, not operator approval):\n{}",
            caller.session_id(),
            serde_json::to_string(&text)?
        );
        let checked = crate::content::check(vec![json!({"type":"text","text":message})])
            .map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
        let origin = InputOrigin::Peer {
            session_id: caller.session_id().into(),
            operation_id: operation.into(),
        };
        tx.execute(
            "UPDATE session_operations SET tool='operator_prompt' WHERE owner_id = ?1 AND operation_id=?2",
            params![self.owner_id(), operation],
        )?;
        tx.execute("UPDATE session_dispatch_queue SET source_id=?3,origin='operator',payload=?4,input_origin=?5 WHERE owner_id = ?1 AND operation_id=?2",params![self.owner_id(),operation,target,serde_json::to_string(&checked.stored)?,serde_json::to_string(&origin)?])?;
        Ok(())
    }
    pub(crate) fn standalone_origin_in(
        &self,
        tx: &Transaction<'_>,
        target: &str,
        operation: &str,
        source: &str,
    ) -> Result<bool> {
        Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM standalone_starts n JOIN sessions s ON s.owner_id = ?1 AND s.id=n.source_id JOIN sessions t ON t.owner_id = ?1 AND t.id=n.target_id JOIN hosts sh ON sh.owner_id = ?1 AND sh.id=s.host_id JOIN hosts th ON th.owner_id = ?1 AND th.id=t.host_id JOIN hat_session_tools g ON g.owner_id = ?1 AND g.hat_id=n.hat_id WHERE n.owner_id = ?1 AND n.operation_id=?2 AND n.target_id=?3 AND n.source_id=?4 AND s.hat_id=n.hat_id AND t.hat_id=n.hat_id AND s.lifecycle<>'deleted' AND t.lifecycle IN ('starting','active','parked') AND t.close_requested=0 AND sh.revoked_at IS NULL AND th.revoked_at IS NULL AND g.delegation_enabled=1 AND g.revision=n.revision AND NOT EXISTS(SELECT 1 FROM purged_hats p WHERE p.owner_id = ?1 AND p.hat_id=n.hat_id))",params![self.owner_id(),operation,target,source],|r|r.get(0))?)
    }
    pub(crate) fn fail_unstarted_standalone_in(
        &self,
        tx: &Transaction<'_>,
        target: &str,
        operation: &str,
        code: &str,
    ) -> Result<()> {
        let changed=tx.execute("UPDATE sessions SET lifecycle='failed',failure_reason=?4,family_dirty=1 WHERE owner_id = ?1 AND id=?2 AND lifecycle='starting' AND agent_session_id IS NULL AND EXISTS(SELECT 1 FROM standalone_starts n WHERE n.owner_id = ?1 AND n.target_id=?2 AND n.operation_id=?3) AND EXISTS(SELECT 1 FROM session_attach_evidence e WHERE e.owner_id = ?1 AND e.session_id=?2 AND e.launch_sent=0)",params![self.owner_id(),target,operation,code])?;
        if changed > 0 {
            crate::store::collector_event(
                tx,
                self.owner_id(),
                target,
                "start_failed",
                json!({"code":code,"message":"The initial task was cancelled before launch."}),
                &crate::store::now(),
            )?;
        }
        Ok(())
    }
    pub(crate) fn cancel_standalone_prompt_in(
        &self,
        tx: &Transaction<'_>,
        target: &str,
        operation: &str,
    ) -> Result<()> {
        let changed = tx.execute("UPDATE session_operations SET state='cancelled',code='initial_task_cancelled' WHERE owner_id = ?1 AND operation_id=?2 AND child_id=?3 AND turn_id IS NULL AND EXISTS(SELECT 1 FROM standalone_starts n WHERE n.owner_id = ?1 AND n.operation_id=?2 AND n.target_id=?3)", params![self.owner_id(), operation, target])?;
        if changed > 0 {
            self.fail_unstarted_standalone_in(tx, target, operation, "initial_task_cancelled")?;
        }
        Ok(())
    }
    pub(crate) fn delete_standalone_links_in(&self, tx: &Transaction<'_>, session: &str) -> Result<()> {
        let rows = {
            let mut q=tx.prepare("SELECT n.target_id,n.operation_id FROM standalone_starts n JOIN session_dispatch_queue q ON q.owner_id = ?1 AND q.operation_id=n.operation_id WHERE n.owner_id = ?1 AND n.source_id=?2 AND json_extract(q.input_origin,'$.kind')='peer'")?;
            q.query_map(params![self.owner_id(), session], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (target, operation) in rows {
            self.fail_unstarted_standalone_in(tx, &target, &operation, "peer_access_changed")?;
        }
        tx.execute("DELETE FROM session_dispatch_queue WHERE owner_id = ?1 AND json_extract(input_origin,'$.kind')='peer' AND operation_id IN (SELECT operation_id FROM standalone_starts WHERE owner_id = ?1 AND (source_id=?2 OR target_id=?2))",params![self.owner_id(),session])?;
        // A user-edited task belongs to the target, including its durable
        // operation. The creator's deletion trigger must not delete that row.
        tx.execute("UPDATE session_operations SET caller_id=child_id,operation_key='operator/'||operation_id,digest='' WHERE owner_id = ?1 AND operation_id IN (SELECT n.operation_id FROM standalone_starts n JOIN session_dispatch_queue q ON q.owner_id = ?1 AND q.operation_id=n.operation_id WHERE n.owner_id = ?1 AND n.source_id=?2 AND n.target_id<>?2 AND json_extract(q.input_origin,'$.kind')='operator')",params![self.owner_id(),session])?;
        tx.execute("DELETE FROM session_operations WHERE owner_id = ?1 AND operation_id IN (SELECT n.operation_id FROM standalone_starts n WHERE n.owner_id = ?1 AND n.source_id=?2 AND NOT EXISTS(SELECT 1 FROM session_dispatch_queue q WHERE q.owner_id = ?1 AND q.operation_id=n.operation_id AND json_extract(q.input_origin,'$.kind')='operator'))",params![self.owner_id(),session])?;
        tx.execute(
            "DELETE FROM standalone_starts WHERE owner_id = ?1 AND (source_id=?2 OR target_id=?2)",
            params![self.owner_id(), session],
        )?;
        Ok(())
    }
}
fn creation_receipt(receipt: OperationReceipt) -> Value {
    json!({"operation_id":receipt.operation_id,"session_id":receipt.child_id,"turn_id":receipt.turn_id,"state":receipt.state})
}
