//! Permission answers can outlive a session or Work assignment. Check current
//! authority both when the operator answers and at each delivery to the host.
use crate::store::Store;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

impl Store {
    pub(crate) fn work_answer_allowed_in(&self, c: &Connection, session: &str, pending: &str) -> Result<bool> {
        let row=c.query_row("SELECT a.host_id,a.cwd,t.hat_id,EXISTS(
            SELECT 1 FROM work_unpaused_tickets u JOIN work_attempt_runner_access x
              ON x.owner_id=u.owner_id AND x.ticket_id=u.id AND x.generation=a.generation
            JOIN sessions session ON session.owner_id=t.owner_id AND session.id=a.session_id AND session.hat_id=t.hat_id
              AND session.host_id=a.host_id AND session.agent=a.agent AND session.cwd=a.cwd AND session.close_requested=0
            WHERE u.owner_id=t.owner_id AND u.id=t.id AND x.phase IN ('starting','running')
            AND (t.status='working' OR (t.status='blocked' AND a.runtime_pending=?3)))
          FROM work_attempts a JOIN work_tickets t ON t.id=a.ticket_id AND t.owner_id=a.owner_id
          WHERE a.session_id=?1 AND a.owner_id=?2",params![session,self.owner_id(),pending],
          |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,bool>(3)?))).optional()?;
        let Some((host, cwd, hat, allowed)) = row else {
            return Ok(true);
        };
        Ok(allowed
            && matches!(hennery_kernel::hats::session_hat_in(c,self.owner_id(),&host,&cwd)?,Some(hennery_kernel::hats::SessionHat::Decided(resolution)) if resolution.hat_id==hat))
    }

    pub(crate) fn deliver_answer_if_current(&self, session: &str, pending: &str, send: impl FnOnce()) -> Result<bool> {
        self.send_work_answer_in(&self.conn(), session, pending, |_| {
            send();
            Ok(true)
        })
    }

    pub(crate) fn send_work_answer_in(
        &self,
        c: &Connection,
        session: &str,
        pending: &str,
        send: impl FnOnce(&Connection) -> Result<bool>,
    ) -> Result<bool> {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        if !self.work_answer_allowed_in(&tx, session, pending)? {
            return Ok(false);
        }
        let sent = send(&tx)?;
        tx.commit()?;
        Ok(sent)
    }
}
