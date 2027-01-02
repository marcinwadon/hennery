use super::*;
use crate::store::Store;
use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const NOT_FOUND: &str = "ticket_not_found";
const INVALID: &str = "invalid_ticket";
const CONFLICT: &str = "ticket_conflict";

fn bounded(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.contains('\0')
}
fn actor_key(actor: &str, key: &str) -> Result<()> {
    ensure!(bounded(actor, 256) && bounded(key, 160), INVALID);
    Ok(())
}
fn terminal(status: &str) -> bool {
    matches!(status, "done" | "cancelled")
}

fn reset_gate(t: &mut Ticket) {
    t.status = "paused".into();
    t.archived = false;
    t.result.clear();
    t.delivery = None;
    t.next_action = "Review the revised gate and approve GO".into();
    for criterion in &mut t.criteria {
        criterion.evidence = None;
    }
}

fn validate(t: &Ticket) -> Result<()> {
    ensure!(
        bounded(&t.title, 500) && bounded(&t.project, 1024) && (0..=3).contains(&t.priority),
        INVALID
    );
    ensure!(
        t.description.len() <= 32768
            && t.original_request.len() <= 32768
            && t.authority.len() <= 8192
            && t.next_action.len() <= 8192
            && t.result.len() <= 16384,
        INVALID
    );
    ensure!(
        t.criteria.len() <= 128
            && t.criteria
                .iter()
                .all(|c| bounded(&c.text, 2048) && c.evidence.as_ref().is_none_or(|e| e.len() <= 8192)),
        INVALID
    );
    ensure!(
        t.steps.len() <= 256 && t.steps.iter().all(|c| bounded(&c.text, 2048)),
        INVALID
    );
    ensure!(
        t.labels.len() <= 64
            && t.labels.iter().all(|s| bounded(s, 100))
            && t.milestone.as_ref().is_none_or(|s| bounded(s, 200)),
        INVALID
    );
    ensure!(
        t.labels.iter().collect::<BTreeSet<_>>().len() == t.labels.len(),
        INVALID
    );
    ensure!(
        matches!(
            t.status.as_str(),
            "queued" | "working" | "waiting" | "blocked" | "paused" | "done" | "cancelled"
        ),
        INVALID
    );
    ensure!(!t.archived || terminal(&t.status), "archive_open_ticket");
    if t.status == "done" {
        ensure!(
            !t.result.trim().is_empty()
                && (t.manual_gate || !t.criteria.is_empty())
                && t.criteria
                    .iter()
                    .all(|c| c.evidence.as_ref().is_some_and(|s| !s.trim().is_empty())),
            "ticket_evidence_required"
        );
    }
    if matches!(t.status.as_str(), "blocked" | "waiting") {
        ensure!(!t.next_action.trim().is_empty(), "ticket_next_action_required");
    }
    Ok(())
}

fn source(src: &Source) -> Result<Source> {
    let url = src.url.trim().split('#').next().unwrap_or_default();
    let uri: axum::http::Uri = url.parse().map_err(|_| anyhow::anyhow!(INVALID))?;
    ensure!(
        bounded(url, 4096)
            && matches!(uri.scheme_str(), Some("https" | "http"))
            && uri.authority().is_some_and(|a| !a.as_str().contains('@')),
        INVALID
    );
    ensure!(
        bounded(&src.provider, 128) && src.external_id.as_ref().is_none_or(|id| bounded(id, 1024)),
        INVALID
    );
    Ok(Source {
        url: crate::work_rules::normalized(url).unwrap_or_else(|_| url.to_owned()),
        ..src.clone()
    })
}

fn digest(kind: &str, id: &str, input: &impl Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&(kind, id, input))?)))
}

fn timestamp() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

fn active_hat(c: &Connection, owner: &str, hat: &str) -> Result<()> {
    let exists:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM hats h WHERE owner_id=?1 AND id=?2 AND NOT EXISTS(SELECT 1 FROM purged_hats p WHERE p.owner_id=h.owner_id AND p.hat_id=h.id))",params![owner,hat],|r|r.get(0))?;
    ensure!(exists, NOT_FOUND);
    Ok(())
}

pub(super) fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<Ticket> {
    let body: String = row.get(0)?;
    let mut t: Ticket = serde_json::from_str(&body)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?;
    t.reviewed_version = row.get(1)?;
    Ok(t)
}

/// Operator direction for a ticket's next round (see
/// [`Store::ticket_instruction_in`]).
#[derive(Clone, Copy)]
pub(crate) struct OperatorInstruction<'a> {
    pub(crate) key: &'a str,
    pub(crate) expected_version: i64,
    pub(crate) replace: bool,
    pub(crate) text: &'a str,
}

impl Store {
    fn ticket_receipt(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        actor: &str,
        key: &str,
        digest: &str,
    ) -> Result<Option<Ticket>> {
        let rec:Option<(String,String)>=tx.query_row("SELECT digest,response FROM work_ticket_receipts WHERE owner_id=?1 AND hat_id=?2 AND actor=?3 AND request_key=?4",params![self.owner_id(),hat,actor,key],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        match rec {
            Some((stored, response)) => {
                ensure!(stored == digest, "ticket_request_conflict");
                Ok(Some(serde_json::from_str(&response)?))
            }
            None => Ok(None),
        }
    }

    fn remember_ticket(&self, tx: &Transaction<'_>, actor: &str, key: &str, digest: &str, t: &Ticket) -> Result<()> {
        tx.execute("INSERT INTO work_ticket_receipts(owner_id,hat_id,actor,request_key,digest,ticket_id,response) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![self.owner_id(),t.hat_id,actor,key,digest,t.id,serde_json::to_string(t)?])?;
        Ok(())
    }

    fn read_ticket(&self, c: &Connection, hat: &str, id: &str) -> Result<Ticket> {
        c.query_row(
            "SELECT body,reviewed_version FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND id=?3",
            params![self.owner_id(), hat, id],
            decode,
        )
        .optional()?
        .ok_or_else(|| anyhow::anyhow!(NOT_FOUND))
    }

    pub fn get_ticket_in(&self, tx: &Transaction<'_>, hat: &str, id: &str) -> Result<Ticket> {
        active_hat(tx, self.owner_id(), hat)?;
        self.read_ticket(tx, hat, id)
    }

    pub fn get_ticket(&self, hat: &str, id: &str) -> Result<Ticket> {
        self.get_ticket_with_host(hat, id, None)
    }

    pub(crate) fn get_ticket_with_host(
        &self,
        hat: &str,
        id: &str,
        ready: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<Ticket> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        let mut t = self.get_ticket_in(&tx, hat, id)?;
        t.dependency_blockers = self.blocking_dependencies(&tx, &t)?;
        if let Some(ready) = ready {
            t.projection = crate::work_runner::projection::page(&tx, self.owner_id(), hat, &[id], ready)?.remove(id);
        }
        t.history = self.history_in(&tx, hat, id, i64::MAX, 200)?;
        tx.commit()?;
        Ok(t)
    }

    fn history_in(&self, tx: &Transaction<'_>, hat: &str, id: &str, before: i64, limit: usize) -> Result<Vec<History>> {
        let mut stmt=tx.prepare("SELECT version,actor,at,summary,changes FROM work_ticket_history WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND version<?4 ORDER BY version DESC LIMIT ?5")?;
        let rows = stmt.query_map(params![self.owner_id(), hat, id, before, limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, String>(4)?))
        })?;
        rows.map(|row| {
            let (version, actor, at, summary, changes) = row?;
            Ok(History {
                version,
                actor,
                at,
                summary,
                changes: serde_json::from_str(&changes)?,
            })
        })
        .collect()
    }
    pub fn ticket_history(&self, hat: &str, id: &str, before: Option<i64>, limit: usize) -> Result<Value> {
        ensure!((1..=200).contains(&limit) && before.is_none_or(|v| v > 0), INVALID);
        let mut c = self.conn();
        let tx = c.transaction()?;
        self.get_ticket_in(&tx, hat, id)?;
        let mut history = self.history_in(&tx, hat, id, before.unwrap_or(i64::MAX), limit + 1)?;
        let next = if history.len() > limit {
            history.pop();
            history.last().map(|h| h.version)
        } else {
            None
        };
        Ok(json!({"history":history,"next_before":next}))
    }

    pub fn ticket_page(&self, hat: &str, after: &str, limit: usize) -> Result<TicketPage> {
        self.ticket_page_with_host(hat, after, limit, None)
    }

    pub(crate) fn ticket_page_with_host(
        &self,
        hat: &str,
        after: &str,
        limit: usize,
        ready: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<TicketPage> {
        ensure!((1..=200).contains(&limit) && after.len() <= 128, INVALID);
        let mut c = self.conn();
        let tx = c.transaction()?;
        self.card_page(&tx, hat, after, limit, ready)
    }

    pub(crate) fn card_page(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        after: &str,
        limit: usize,
        ready: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<TicketPage> {
        ensure!((1..=200).contains(&limit) && after.len() <= 128, INVALID);
        active_hat(tx, self.owner_id(), hat)?;
        let mut tickets = {
            let mut stmt=tx.prepare("SELECT body,reviewed_version FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND id>?3 ORDER BY id LIMIT ?4")?;
            stmt.query_map(params![self.owner_id(), hat, after, (limit + 1) as i64], decode)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let next_cursor = if tickets.len() > limit {
            tickets.pop();
            tickets.last().map(|t| t.id.clone())
        } else {
            None
        };
        let ids: Vec<_> = tickets.iter().map(|t| t.id.as_str()).collect();
        let mut projections = match ready {
            Some(ready) => crate::work_runner::projection::page(tx, self.owner_id(), hat, &ids, ready)?,
            None => Default::default(),
        };
        // Aggregate both card decorations in one bounded query for the whole page.
        {
            let mut query=tx.prepare("SELECT t.id,
                (SELECT count(*) FROM native_work_links l WHERE l.owner_id=t.owner_id AND l.hat_id=t.hat_id AND l.ticket_id=t.id AND l.url<>coalesce(json_extract(t.body,'$.source.url'),'')),
                (SELECT json_group_array(json_object('id',p.id,'title',json_extract(p.body,'$.title'),'status',p.status) ORDER BY p.id)
                 FROM work_ticket_dependencies d CROSS JOIN work_tickets p ON p.owner_id=d.owner_id AND p.hat_id=d.hat_id AND p.id=d.dependency_id
                 WHERE d.owner_id=t.owner_id AND d.hat_id=t.hat_id AND d.ticket_id=t.id AND p.status<>'done')
                FROM work_tickets t WHERE t.owner_id=?1 AND t.hat_id=?2 AND t.id IN(SELECT value FROM json_each(?3)) ORDER BY t.id")?;
            let mut rows = query.query(params![self.owner_id(), hat, serde_json::to_string(&ids)?])?;
            for ticket in &mut tickets {
                let row = rows.next()?.ok_or_else(|| anyhow::anyhow!(NOT_FOUND))?;
                ensure!(row.get::<_, String>(0)? == ticket.id, NOT_FOUND);
                ticket.linked_sources = row.get(1)?;
                ticket.dependency_blockers = serde_json::from_str(&row.get::<_, String>(2)?)?;
                ticket.projection = projections.remove(&ticket.id);
            }
        }
        Ok(TicketPage { tickets, next_cursor })
    }

    pub fn create_ticket(&self, hat: &str, actor: &str, input: &CreateTicket) -> Result<Ticket> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        let out = self.create_ticket_in(&tx, hat, actor, input)?;
        tx.commit()?;
        Ok(out)
    }

    pub fn create_ticket_in(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        actor: &str,
        input: &CreateTicket,
    ) -> Result<Ticket> {
        self.create_ticket_with_initial_state_in(tx, hat, actor, input, "queued")
    }

    pub(crate) fn create_paused_ticket_in(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        actor: &str,
        input: &CreateTicket,
        manual_gate: bool,
    ) -> Result<Ticket> {
        self.create_ticket_with_initial_state_in(
            tx,
            hat,
            actor,
            input,
            if manual_gate { "manual_gate" } else { "paused" },
        )
    }

    fn create_ticket_with_initial_state_in(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        actor: &str,
        input: &CreateTicket,
        initial: &str,
    ) -> Result<Ticket> {
        active_hat(tx, self.owner_id(), hat)?;
        actor_key(actor, &input.request_key)?;
        let hash = digest(
            match initial {
                "manual_gate" => "create_gate",
                "paused" => "create_paused",
                _ => "create",
            },
            "",
            input,
        )?;
        if let Some(t) = self.ticket_receipt(tx, hat, actor, &input.request_key, &hash)? {
            return Ok(t);
        }
        if let Some(expected) = input.expected_runner_revision {
            let runner: Option<(i64, Option<String>)> = tx.query_row(
                "SELECT revision,quick_request_authority FROM work_runners WHERE owner_id=?1 AND hat_id=?2 AND project=?3",
                params![self.owner_id(), hat, input.project], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?;
            let (revision, authority) = runner.unwrap_or_default();
            ensure!(
                revision == expected && authority.filter(|s| !s.is_empty()).is_none_or(|a| a == input.authority),
                CONFLICT
            );
        }
        let source = input.source.as_ref().map(source).transpose()?;
        if let Some(s) = &source {
            let existing=tx.query_row("SELECT body,reviewed_version FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND id=coalesce(
                (SELECT ticket_id FROM native_work_links WHERE owner_id=?1 AND hat_id=?2 AND url=?3 AND owns_object=1),
                (SELECT id FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND json_extract(body,'$.source.url')=?3))",
               params![self.owner_id(),hat,s.url],decode).optional()?;
            if let Some(t) = existing {
                ensure!(t.project == input.project, "source_conflict");
                self.remember_ticket(tx, actor, &input.request_key, &hash, &t)?;
                return Ok(t);
            }
        }
        let now = timestamp();
        let t = Ticket {
            projection: None,
            id: uuid::Uuid::now_v7().to_string(),
            hat_id: hat.into(),
            project: input.project.clone(),
            version: 1,
            reviewed_version: 0,
            dependency_blockers: vec![],
            title: input.title.trim().into(),
            provisional_title: input.provisional_title,
            description: input.description.clone(),
            authority: input.authority.clone(),
            require_operator_access: input.require_operator_access,
            original_request: input.original_request.clone().unwrap_or_else(|| input.title.clone()),
            criteria: input.criteria.clone(),
            steps: input.steps.clone(),
            labels: input.labels.clone(),
            milestone: input.milestone.clone(),
            plan_resources: input.plan_resources.clone(),
            parent_id: input.parent_id.clone(),
            dependencies: input.dependencies.clone(),
            source,
            linked_sources: 0,
            priority: input.priority,
            status: if initial == "queued" { "queued" } else { "paused" }.into(),
            manual_gate: initial == "manual_gate",
            archived: false,
            next_action: if initial == "manual_gate" {
                "Review the prerequisites and approve GO"
            } else if initial == "paused" {
                "Start the next round when ready"
            } else if input.criteria.is_empty() {
                "Clarify acceptance criteria"
            } else {
                "Assign work"
            }
            .into(),
            result: String::new(),
            delivery: None,
            created_at: now,
            updated_at: now,
            history: vec![],
        };
        validate(&t)?;
        self.check_parent(tx, &t)?;
        self.check_links(tx, &t)?;
        tx.execute("INSERT INTO work_tickets(id,owner_id,hat_id,project,parent_id,status,version,body,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,1,?7,?8,?8)",params![t.id,self.owner_id(),hat,t.project,t.parent_id,t.status,serde_json::to_string(&t)?,now])?;
        self.ensure_categories(tx, &t)?;
        self.record_links(tx, &t)?;
        self.notify_parents(tx, &t, actor)?;
        save_history(
            tx,
            self.owner_id(),
            &t,
            actor,
            "Created ticket",
            &serde_json::to_value(input)?,
        )?;
        self.remember_ticket(tx, actor, &input.request_key, &hash, &t)?;
        Ok(t)
    }

    fn check_parent(&self, tx: &Transaction<'_>, t: &Ticket) -> Result<()> {
        if let Some(parent) = &t.parent_id {
            let p = self.read_ticket(tx, &t.hat_id, parent)?;
            ensure!(p.project == t.project && p.id != t.id, "invalid_ticket_parent");
            let ancestors = self.ancestors(tx, &p)?;
            ensure!(!ancestors.iter().any(|a| a.id == t.id), "invalid_ticket_parent");
            if !terminal(&t.status) {
                ensure!(
                    p.status != "cancelled" && !ancestors.iter().any(|a| a.status == "cancelled"),
                    "ticket_parent_cancelled"
                );
            }
        }
        Ok(())
    }

    pub fn update_ticket(&self, hat: &str, id: &str, actor: &str, input: &UpdateTicket) -> Result<Ticket> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        let out = self.update_ticket_in(&tx, hat, id, actor, input)?;
        tx.commit()?;
        Ok(out)
    }

    pub fn update_ticket_in(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        id: &str,
        actor: &str,
        input: &UpdateTicket,
    ) -> Result<Ticket> {
        active_hat(tx, self.owner_id(), hat)?;
        actor_key(actor, &input.request_key)?;
        ensure!(input.expected_version > 0, INVALID);
        let hash = digest("edit", id, input)?;
        if let Some(t) = self.ticket_receipt(tx, hat, actor, &input.request_key, &hash)? {
            return Ok(t);
        }
        let mut t = self.read_ticket(tx, hat, id)?;
        ensure!(t.version == input.expected_version, CONFLICT);
        let before = t.clone();
        macro_rules! field { ($($f:ident),+) => { $(if let Some(v)=&input.$f {t.$f=v.clone();})+ }; }
        field!(
            title,
            description,
            criteria,
            steps,
            labels,
            milestone,
            plan_resources,
            parent_id,
            dependencies,
            authority,
            require_operator_access,
            priority,
            status,
            archived,
            next_action,
            result
        );
        t.title = t.title.trim().to_owned();
        let changed_criteria = before
            .criteria
            .iter()
            .map(|c| &c.text)
            .ne(t.criteria.iter().map(|c| &c.text));
        let changed_scope = before.title != t.title
            || before.description != t.description
            || changed_criteria
            || before.authority != t.authority
            || before.require_operator_access != t.require_operator_access;
        let enriching_title = before.provisional_title && actor.starts_with("session:");
        if input.title.is_some() {
            t.provisional_title = false;
        }
        let requires_confirmation = before.require_operator_access != t.require_operator_access
            || before.authority != t.authority
            || (before.title != t.title && !enriching_title)
            || (!before.description.is_empty() && before.description != t.description)
            || (!before.criteria.is_empty() && changed_criteria);
        if requires_confirmation {
            ensure!(
                actor == "operator" && input.scope_confirmed,
                "ticket_scope_confirmation"
            );
            // Evidence from a superseded definition cannot close the new one.
            for c in &mut t.criteria {
                c.evidence = None;
            }
            if matches!(t.status.as_str(), "working" | "done" | "blocked" | "waiting") {
                t.status = "queued".into();
                t.next_action = "Re-evaluate the revised scope and criteria".into();
            }
        }
        if actor == "operator" && t.status != before.status && t.status == "working" {
            bail!("ticket_assignment_required");
        }
        // A scheduled recheck or source wake is a normal continuation. Keep
        // location fencing active and reserve the retry budget for failures.
        if before.status == "waiting" && t.status == "queued" {
            tx.execute(
                "UPDATE work_attempts SET budget=min(budget,1), next_check=NULL
                 WHERE owner_id=?1 AND ticket_id=?2 AND next_check IS NOT NULL AND effect_pending=0
                 AND generation=(SELECT max(generation) FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2)",
                params![self.owner_id(), id],
            )?;
        }
        let changing_state = t.status != before.status;
        if changing_state && matches!(actor, "operator" | "source-observer") {
            let (active,unresolved):(bool,bool)=tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 AND phase IN ('reserved','starting','running','stopping')),
                   coalesce((SELECT effect_pending FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 ORDER BY generation DESC LIMIT 1),0)",
                params![self.owner_id(),id],|r|Ok((r.get(0)?,r.get(1)?)))?;
            if unresolved && changed_scope && t.status == "queued" {
                t.status = "blocked".into();
                t.next_action = "Verify the prior external effect before running the revised ticket".into();
            } else if unresolved && !matches!(t.status.as_str(), "paused" | "blocked" | "cancelled") {
                bail!("ticket_effect_uncertain");
            }
            if active
                && (actor == "source-observer"
                    || (!changed_scope && !matches!(t.status.as_str(), "paused" | "cancelled" | "blocked")))
            {
                bail!("ticket_active_attempt");
            }
            if before.status == "blocked" && t.status == "queued" && !changed_scope {
                bail!("ticket_requires_answer")
            }
        }
        if terminal(&before.status) && !terminal(&t.status) {
            t.archived = false;
        }
        if (before.title != t.title || before.description != t.description) && input.criteria.is_none() {
            for c in &mut t.criteria {
                c.evidence = None;
            }
            if t.status == "done" {
                t.status = "queued".into();
                t.archived = false;
                t.next_action = "Recheck changed scope".into();
            }
        }
        let changed_links = before.dependencies != t.dependencies || before.parent_id != t.parent_id;
        if t.manual_gate {
            if actor == "operator:go" {
                ensure!(before.status == "paused" && t.status == "done", "work_gate_state");
            } else {
                // A revised gate must be reviewed again, like an invalidated
                // prerequisite. Only the dedicated GO action can complete it.
                if before.status == "done" && (changed_scope || changed_links || t.status == "paused") {
                    reset_gate(&mut t);
                }
                ensure!(
                    matches!(t.status.as_str(), "paused" | "cancelled")
                        || (before.status == "done"
                            && t.status == "done"
                            && before.criteria == t.criteria
                            && before.result == t.result),
                    "work_gate_state"
                );
            }
        }
        validate(&t)?;
        self.check_parent(tx, &t)?;
        if changed_links {
            self.check_links(tx, &t)?;
        }
        if t.status == "done" {
            ensure!(
                self.blocking_dependencies(tx, &t)?.is_empty(),
                "ticket_dependency_incomplete"
            );
            let open: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_tickets WHERE parent_id=?1 AND owner_id=?2 AND hat_id=?3 AND status<>'done')",
                params![id,self.owner_id(),hat],
                |r| r.get(0),
            )?;
            ensure!(!open, "ticket_children_incomplete");
        }
        t.version += 1;
        t.updated_at = timestamp();
        self.capture_delivery(tx, &before, &mut t, actor, input)?;
        let new = serde_json::to_value(&t)?;
        let old = serde_json::to_value(&before)?;
        let mut changes = serde_json::Map::new();
        for (key, value) in new.as_object().expect("ticket serializes as object") {
            if key != "version" && key != "updated_at" && old.get(key) != Some(value) {
                changes.insert(key.clone(), value.clone());
            }
        }
        ensure!(!changes.is_empty(), "ticket_unchanged");
        let summary = if before.status != t.status {
            format!("{} → {}", before.status, t.status)
        } else {
            format!("Updated {}", changes.keys().cloned().collect::<Vec<_>>().join(", "))
        };
        let changed_basis = before.status != t.status
            || before.criteria != t.criteria
            || before.result != t.result
            || changed_scope
            || changed_links;
        if before.parent_id != t.parent_id {
            // The old parent's completion evidence may have included this child.
            self.notify_parents(tx, &before, actor)?;
        }
        self.ensure_categories(tx, &t)?;
        self.persist_edit(tx, &t, actor, &summary, &Value::Object(changes))?;
        if changed_links {
            self.record_links(tx, &t)?;
        }
        if changed_basis {
            self.notify_parents(tx, &t, actor)?;
        }
        if t.status == "cancelled" && before.status != "cancelled" {
            self.cancel_children(tx, &t, actor)?;
        }
        if changed_scope && actor == "operator" {
            tx.execute("UPDATE work_attempts SET phase='stopping',changed_at=?2 WHERE owner_id=?1 AND ticket_id=?3 AND phase IN ('starting','running')",
                params![self.owner_id(), t.updated_at,t.id])?;
        }
        if changed_links || changing_state {
            // A quick pause/resume cannot revive the superseded worker between ticks.
            tx.execute(
                "UPDATE work_attempts SET phase='stopping',changed_at=?2 WHERE owner_id=?1
                AND phase IN ('starting','running') AND ticket_id IN (
                    SELECT t.id FROM work_tickets t WHERE t.owner_id=?1 AND t.hat_id=?3
                    AND ((t.status<>'working' AND NOT(t.status='blocked' AND work_attempts.runtime_pending IS NOT NULL)) OR NOT EXISTS(SELECT 1 FROM work_unpaused_tickets u WHERE u.id=t.id AND u.owner_id=t.owner_id)))",
                params![self.owner_id(), t.updated_at, t.hat_id],
            )?;
        }
        self.remember_ticket(tx, actor, &input.request_key, &hash, &t)?;
        Ok(t)
    }

    /// Record operator direction for the ticket's next round. `replace`
    /// supersedes every earlier instruction for the worker; history keeps
    /// them. The version bump makes a running worker reread on its next
    /// report.
    pub(crate) fn ticket_instruction_in(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        id: &str,
        i: &OperatorInstruction<'_>,
    ) -> Result<Ticket> {
        let OperatorInstruction {
            key,
            expected_version,
            replace,
            text,
        } = *i;
        const ACTOR: &str = "operator:instruction";
        actor_key(ACTOR, key)?;
        ensure!(bounded(text, 6000), INVALID);
        let mode = if replace { "replace" } else { "append" };
        let hash = digest("instruction", id, &(expected_version, mode, text))?;
        if let Some(t) = self.ticket_receipt(tx, hat, ACTOR, key, &hash)? {
            return Ok(t);
        }
        let mut t = self.get_ticket_in(tx, hat, id)?;
        ensure!(t.version == expected_version, CONFLICT);
        ensure!(!terminal(&t.status), "ticket_closed");
        t.version += 1;
        t.updated_at = timestamp();
        let summary = if replace {
            "Replaced instructions for the next round"
        } else {
            "Added an instruction for the next round"
        };
        self.persist_edit(tx, &t, ACTOR, summary, &json!({"instruction":text,"mode":mode}))?;
        self.remember_ticket(tx, ACTOR, key, &hash, &t)?;
        Ok(t)
    }

    /// The operator's instructions a worker must follow: the latest
    /// replacement and everything added after it, oldest first.
    pub(crate) fn operator_instructions_in(&self, tx: &Transaction<'_>, hat: &str, id: &str) -> Result<Vec<Value>> {
        let mut q = tx.prepare(
            "SELECT version,at,json_extract(changes,'$.mode'),json_extract(changes,'$.instruction') FROM work_ticket_history
             WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND actor='operator:instruction'
               AND version>=coalesce((SELECT max(version) FROM work_ticket_history WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3
                 AND actor='operator:instruction' AND json_extract(changes,'$.mode')='replace'),0)
             ORDER BY version DESC LIMIT 20",
        )?;
        let mut rows = q
            .query_map(params![self.owner_id(), hat, id], |r| {
                Ok(json!({"version":r.get::<_,i64>(0)?,"at":r.get::<_,i64>(1)?,"mode":r.get::<_,String>(2)?,"text":r.get::<_,String>(3)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
        Ok(rows)
    }

    pub(crate) fn ticket_fact_in(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        id: &str,
        actor: &str,
        summary: &str,
        changes: &Value,
    ) -> Result<Ticket> {
        let mut t = self.get_ticket_in(tx, hat, id)?;
        t.version += 1;
        t.updated_at = timestamp();
        self.persist_edit(tx, &t, actor, summary, changes)?;
        Ok(t)
    }
    fn persist_edit(
        &self,
        tx: &Transaction<'_>,
        t: &Ticket,
        actor: &str,
        summary: &str,
        changes: &Value,
    ) -> Result<()> {
        let count=tx.execute("UPDATE work_tickets SET parent_id=?3,status=?4,version=?5,body=?6,updated_at=?7 WHERE id=?1 AND owner_id=?2 AND version=?8",params![t.id,self.owner_id(),t.parent_id,t.status,t.version,serde_json::to_string(t)?,t.updated_at,t.version-1])?;
        ensure!(count == 1, CONFLICT);
        if changes.get("status").is_some() {
            crate::work_notices::transition(tx, self.owner_id(), t)?;
        }
        save_history(tx, self.owner_id(), t, actor, summary, changes)
    }

    fn ancestors(&self, tx: &Transaction<'_>, ticket: &Ticket) -> Result<Vec<Ticket>> {
        let mut stmt = tx.prepare(
            "WITH RECURSIVE ancestors(id) AS (
                SELECT parent_id FROM work_tickets WHERE id=?1 AND owner_id=?2 AND hat_id=?3
                UNION SELECT p.parent_id FROM work_tickets p JOIN ancestors a ON p.id=a.id
                      WHERE p.owner_id=?2 AND p.hat_id=?3
             ) SELECT t.body,t.reviewed_version FROM work_tickets t JOIN ancestors a ON a.id=t.id
               WHERE t.owner_id=?2 AND t.hat_id=?3",
        )?;
        Ok(stmt
            .query_map(params![ticket.id, self.owner_id(), ticket.hat_id], decode)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn notify_parents(&self, tx: &Transaction<'_>, t: &Ticket, actor: &str) -> Result<()> {
        for mut p in self.completion_dependents(tx, t)? {
            if p.status == "cancelled" {
                continue;
            }
            p.version += 1;
            p.updated_at = t.updated_at;
            if p.status == "done" && p.manual_gate {
                reset_gate(&mut p);
            } else if p.status == "done" {
                p.status = "queued".into();
                p.archived = false;
                p.result.clear();
                p.delivery = None;
                for criterion in &mut p.criteria {
                    criterion.evidence = None;
                }
                p.next_action = format!("Recheck prerequisite {}", t.id);
            }
            if t.status == "cancelled"
                && matches!(p.status.as_str(), "queued" | "working" | "waiting")
                && (p.dependencies.contains(&t.id) || t.parent_id.as_ref() == Some(&p.id))
            {
                p.status = "blocked".into();
                p.next_action = format!(
                    "Required ticket {} was cancelled. Should it be reopened or removed from the completion criteria?",
                    t.id
                );
            }
            self.persist_edit(
                tx,
                &p,
                actor,
                "Prerequisite completion basis changed",
                &json!({"prerequisite":t.id,"prerequisite_version":t.version,"status":p.status}),
            )?;
        }
        Ok(())
    }

    fn cancel_children(&self, tx: &Transaction<'_>, t: &Ticket, actor: &str) -> Result<()> {
        let mut stmt = tx.prepare(
            "WITH RECURSIVE parts(id) AS (
                SELECT id FROM work_tickets WHERE parent_id=?1 AND owner_id=?2 AND hat_id=?3
                UNION SELECT t.id FROM work_tickets t JOIN parts p ON t.parent_id=p.id
                      WHERE t.owner_id=?2 AND t.hat_id=?3
             ) SELECT t.body,t.reviewed_version FROM work_tickets t JOIN parts p ON p.id=t.id
               WHERE t.owner_id=?2 AND t.hat_id=?3 AND t.status NOT IN ('done','cancelled')",
        )?;
        let children = stmt
            .query_map(params![t.id, self.owner_id(), t.hat_id], decode)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for saved in children {
            let mut child = self.read_ticket(tx, &t.hat_id, &saved.id)?;
            child.version += 1;
            child.updated_at = t.updated_at;
            child.status = "cancelled".into();
            child.next_action.clear();
            self.persist_edit(
                tx,
                &child,
                actor,
                "Cancelled with parent",
                &json!({"parent":t.id,"status":"cancelled"}),
            )?;
            self.notify_parents(tx, &child, actor)?;
        }
        Ok(())
    }

    pub fn mark_tickets_reviewed(&self, hat: &str, tickets: &[(String, i64)]) -> Result<()> {
        ensure!(tickets.len() <= 200, INVALID);
        let mut c = self.conn();
        let tx = c.transaction()?;
        active_hat(&tx, self.owner_id(), hat)?;
        for (id, version) in tickets {
            ensure!(*version > 0, INVALID);
            let n=tx.execute("UPDATE work_tickets SET reviewed_version=max(reviewed_version,?4) WHERE owner_id=?1 AND hat_id=?2 AND id=?3 AND version>=?4",params![self.owner_id(),hat,id,version])?;
            ensure!(n == 1, CONFLICT);
        }
        tx.commit()?;
        Ok(())
    }
}

fn save_history(
    tx: &Transaction<'_>,
    owner: &str,
    t: &Ticket,
    actor: &str,
    summary: &str,
    changes: &Value,
) -> Result<()> {
    tx.execute(
        "INSERT INTO work_ticket_history(ticket_id,version,actor,at,summary,changes,owner_id,hat_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            t.id,
            t.version,
            actor,
            t.updated_at,
            summary,
            serde_json::to_string(changes)?,owner,t.hat_id
        ],
    )?;
    Ok(())
}

impl Store {
    fn ensure_categories(&self, tx: &Transaction<'_>, t: &Ticket) -> Result<()> {
        let mut stmt=tx.prepare_cached("INSERT INTO work_ticket_categories(owner_id,hat_id,project,kind,name) VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING")?;
        for (kind, name) in t
            .labels
            .iter()
            .map(|name| ("label", name))
            .chain(t.milestone.iter().map(|name| ("milestone", name)))
        {
            stmt.execute(params![self.owner_id(), t.hat_id, t.project, kind, name])?;
        }
        Ok(())
    }

    pub fn ticket_categories(&self, hat: &str, project: &str) -> Result<Categories> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        self.ticket_categories_in(&tx, hat, project)
    }

    pub(crate) fn ticket_categories_in(&self, tx: &Transaction<'_>, hat: &str, project: &str) -> Result<Categories> {
        ensure!(bounded(project, 1024), INVALID);
        active_hat(tx, self.owner_id(), hat)?;
        let mut result = Categories::default();
        {
            let mut query=tx.prepare("SELECT kind,name FROM work_ticket_categories WHERE owner_id=?1 AND hat_id=?2 AND project=?3 ORDER BY name")?;
            let rows = query.query_map(params![self.owner_id(), hat, project], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (kind, name) = row?;
                if kind == "label" {
                    result.labels.push(name)
                } else {
                    result.milestones.push(name)
                }
            }
        }
        Ok(result)
    }

    pub fn change_ticket_category(&self, hat: &str, i: &CategoryChange) -> Result<()> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        self.change_ticket_category_in(&tx, hat, i)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn categories_config_in(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        project: &str,
        expected: &Value,
        change: &Value,
    ) -> Result<Value> {
        let input: CategoryChange = serde_json::from_value(change.clone())?;
        ensure!(input.project == project, INVALID);
        ensure!(
            serde_json::to_value(self.ticket_categories_in(tx, hat, project)?)? == *expected,
            CONFLICT
        );
        self.change_ticket_category_in(tx, hat, &input)?;
        Ok(serde_json::to_value(self.ticket_categories_in(tx, hat, project)?)?)
    }

    fn change_ticket_category_in(&self, tx: &Transaction<'_>, hat: &str, i: &CategoryChange) -> Result<()> {
        active_hat(tx, self.owner_id(), hat)?;
        actor_key("operator", &i.request_key)?;
        let max = match i.kind.as_str() {
            "label" => 100,
            "milestone" => 200,
            _ => bail!(INVALID),
        };
        ensure!(bounded(&i.project, 1024) && bounded(&i.name, max), INVALID);
        match i.action.as_str() {
            "create" | "delete" => ensure!(i.new_name.is_none(), INVALID),
            "rename" => ensure!(
                i.new_name.as_ref().is_some_and(|s| bounded(s, max) && *s != i.name),
                INVALID
            ),
            _ => bail!(INVALID),
        }
        let hash = digest("category", "", i)?;
        let known: Option<String> = tx
            .query_row(
                "SELECT digest FROM work_category_receipts WHERE owner_id=?1 AND hat_id=?2 AND request_key=?3",
                params![self.owner_id(), hat, i.request_key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(known) = known {
            ensure!(known == hash, "ticket_request_conflict");
            return Ok(());
        }
        if i.action == "create" || i.action == "rename" {
            let target = i.new_name.as_deref().unwrap_or(&i.name);
            let inserted=tx.execute("INSERT INTO work_ticket_categories(owner_id,hat_id,project,kind,name) VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",params![self.owner_id(),hat,i.project,i.kind,target])?;
            ensure!(inserted == 1, CONFLICT);
        }
        if i.action != "create" {
            let removed=tx.execute("DELETE FROM work_ticket_categories WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND kind=?4 AND name=?5",params![self.owner_id(),hat,i.project,i.kind,i.name])?;
            ensure!(removed == 1, NOT_FOUND);
            let mut stmt=tx.prepare("SELECT body,reviewed_version FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND ((?4='milestone' AND json_extract(body,'$.milestone')=?5) OR (?4='label' AND EXISTS (SELECT 1 FROM json_each(body,'$.labels') WHERE value=?5)))")?;
            let affected = stmt
                .query_map(params![self.owner_id(), hat, i.project, i.kind, i.name], decode)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for mut t in affected {
                if i.kind == "label" {
                    t.labels.retain(|name| *name != i.name);
                    if let Some(new) = &i.new_name {
                        t.labels.push(new.clone());
                    }
                } else {
                    t.milestone.clone_from(&i.new_name);
                }
                t.version += 1;
                t.updated_at = timestamp();
                self.persist_edit(
                    tx,
                    &t,
                    "operator",
                    "Updated project category",
                    &json!({"kind":i.kind,"from":i.name,"to":i.new_name}),
                )?;
            }
        }
        tx.execute(
            "INSERT INTO work_category_receipts(owner_id,hat_id,request_key,digest) VALUES(?1,?2,?3,?4)",
            params![self.owner_id(), hat, i.request_key, hash],
        )?;
        Ok(())
    }
}
