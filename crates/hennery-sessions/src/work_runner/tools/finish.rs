//! An operator can authorise one fixed, read-only PR check per attempt.
//! Reserve before I/O, then revalidate the assignment and consent under the
//! report transaction. A lost probe never buys another read on this generation.
use super::{Report, access, assigned, receipt};
use crate::{
    AppState,
    delegation::SessionToolContext,
    store::Store,
    tickets::Ticket,
    work_rules::{linked::checks, observer_access},
};
use anyhow::{Context, Result, ensure};
use hennery_gateway::identity::SessionIdentity;
use hennery_kernel::secret::unix_now;
use hennery_proto::github::WorkGithubRead;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

const DENIED: &str = "work_finish_check";
#[derive(PartialEq)]
struct Permit {
    host: String,
    url: String,
    repo: String,
    number: u64,
    pull_id: String,
    epoch: i64,
    generation: i64,
    head: String,
    version: i64,
    ticket: String,
    updated: i64,
}
pub(super) struct Observation {
    permit: Permit,
    check: Value,
}

fn permit(
    tx: &Transaction<'_>,
    store: &Store,
    c: &SessionToolContext,
    t: &Ticket,
    a: &Report,
) -> Result<Option<Permit>> {
    let owner = store.owner_id();
    let row=tx.query_row("SELECT o.contract,o.epoch,o.url,o.observer,o.baseline,o.checks_revoked,o.project,
        EXISTS(SELECT 1 FROM native_work_links l WHERE l.owner_id=o.owner_id AND l.hat_id=o.hat_id AND l.ticket_id=o.ticket_id AND l.url=o.url AND l.owns_object=1),
        json_extract(o.latest,'$.updated')
        FROM work_origins o WHERE o.owner_id=?1 AND o.hat_id=?2 AND o.ticket_id=?3 AND json_type(o.contract,'$.verify_until') IS NOT NULL",
        params![owner,c.hat_id(),t.id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,
        r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,bool>(5)?,r.get::<_,String>(6)?,r.get::<_,bool>(7)?,r.get::<_,i64>(8)?))).optional()?;
    let Some((contract, epoch, url, host, base, revoked, project, owned, updated)) = row else {
        return Ok(None);
    };
    let contract: Value = serde_json::from_str(&contract)?;
    let base: Value = serde_json::from_str(&base)?;
    let (generation, pending): (i64, bool) = tx.query_row(
        "SELECT generation,effect_pending FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 AND session_id=?3",
        params![owner, t.id, c.session_id()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(!pending, "work_effect_unresolved");
    ensure!(t.version == a.expected_version, "ticket_conflict");
    ensure!(
        !revoked
            && owned
            && project == t.project
            && contract["verify_until"].as_i64().is_some_and(|end| end > unix_now())
            && generation <= super::super::OUTCOME_LIMIT
            && contract["scope"] == t.description
            && t.criteria.len() == 1
            && contract["finish"] == t.criteria[0].text
            && base["url"] == url
            && base["provider"] == "github"
            && base["kind"] == "pull"
            && base["pull_id"] == contract["pull_id"]
            && base["identity"] == contract["identity"],
        DENIED
    );
    observer_access(tx, owner, c.hat_id(), Some(&host)).map_err(|_| anyhow::anyhow!(DENIED))?;
    let head = a
        .observed_head
        .as_deref()
        .filter(|s| checks::valid_head(s))
        .context(DENIED)?;
    ensure!(
        a.wait_reason.is_none()
            && a.wait_source.is_none()
            && a.next_check.is_none()
            && !a.request_key.trim().is_empty()
            && a.request_key.len() <= 160
            && !a.note.trim().is_empty()
            && a.note.len() <= 8000,
        "invalid_arguments"
    );
    ensure!(
        a.result.as_ref().is_some_and(|s| !s.trim().is_empty())
            && a.criteria
                .as_ref()
                .unwrap_or(&t.criteria)
                .iter()
                .map(|x| &x.text)
                .eq(t.criteria.iter().map(|x| &x.text))
            && a.criteria
                .as_ref()
                .unwrap_or(&t.criteria)
                .iter()
                .all(|x| x.evidence.as_ref().is_some_and(|s| !s.trim().is_empty())),
        "ticket_evidence_required"
    );
    Ok(Some(Permit {
        host,
        url,
        epoch,
        generation,
        version: t.version,
        ticket: t.id.clone(),
        head: head.into(),
        updated,
        repo: base["repository"].as_str().context(DENIED)?.into(),
        number: base["number"].as_u64().context(DENIED)?,
        pull_id: contract["pull_id"].as_str().context(DENIED)?.into(),
    }))
}

fn reserve(store: &Store, identity: &SessionIdentity, args: &Value) -> Result<Option<Permit>> {
    let mut conn = store.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (c, _) = access(&tx, store, identity, true)?;
    let a: Report = serde_json::from_value(args.clone()).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    if receipt(
        &tx,
        store,
        c.session_id(),
        &a.request_key,
        &serde_json::to_string(&("work_report", args))?,
    )?
    .is_some()
    {
        return Ok(None);
    }
    let (t, _) = assigned(&tx, store, &c)?;
    let Some(p) = permit(&tx, store, &c, &t, &a)? else {
        return Ok(None);
    };
    let reservation = json!({"state":"reserved","head":p.head,"epoch":p.epoch,"version":p.version,"at":unix_now()});
    ensure!(tx.execute("UPDATE work_attempts SET outcome_check=?4 WHERE owner_id=?1 AND ticket_id=?2 AND session_id=?3 AND outcome_check IS NULL",
        params![store.owner_id(),t.id,c.session_id(),reservation.to_string()])?==1,DENIED);
    tx.commit()?;
    Ok(Some(p))
}

pub(super) async fn probe(state: &AppState, identity: &SessionIdentity, args: &Value) -> Result<Option<Observation>> {
    let Some(p) = reserve(&state.store, identity, args)? else {
        return Ok(None);
    };
    let (o, r) = p.repo.split_once('/').context(DENIED)?;
    let result = state
        .hub
        .work_github(
            &p.host,
            WorkGithubRead::Pull { number: p.number },
            json!({"o":o,"r":r,"n":p.number}),
        )
        .await;
    let mut check = json!({"state":"unverified"});
    if let Ok(v) = result {
        let pull = &v["data"]["repository"]["pullRequest"];
        let updated = pull["updatedAt"]
            .as_str()
            .and_then(|s| time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok());
        if v.get("errors").is_none()
            && pull["id"] == p.pull_id
            && pull["number"] == p.number
            && pull["url"].as_str().is_some_and(|url| url.eq_ignore_ascii_case(&p.url))
            && updated.is_some_and(|at| at.unix_timestamp() >= p.updated)
        {
            check = checks::evaluate(pull, &p.head);
            // Retain a binding to the observed inputs without copying source
            // bodies, reviewer names, provider tokens or check annotations.
            check["revision"] = json!(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(serde_json::to_vec(
                &json!([
                    p.pull_id,
                    pull["updatedAt"],
                    pull["headRefOid"],
                    pull["proofHead"],
                    pull["reviewDecision"],
                    pull["latestOpinionatedReviews"],
                    pull["proofThreads"]
                ])
            )?)));
            if let Some(head) = pull["headRefOid"].as_str().filter(|s| checks::valid_head(s)) {
                check["observed_head"] = json!(head);
            }
        }
    }
    check["head"] = json!(p.head);
    check["at"] = json!(unix_now());
    check["epoch"] = json!(p.epoch);
    check["version"] = json!(p.version);
    Ok(Some(Observation { permit: p, check }))
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    store: &Store,
    c: &SessionToolContext,
    t: &Ticket,
    a: &mut Report,
    observation: Option<Observation>,
) -> Result<Option<Value>> {
    if a.outcome != "done" {
        return Ok(None);
    }
    let Some(p) = permit(tx, store, c, t, a)? else {
        ensure!(observation.is_none(), DENIED);
        return Ok(None);
    };
    let Observation { permit, check } = observation.context(DENIED)?;
    ensure!(
        permit == p && check["at"].as_i64().is_some_and(|at| at + 60 > unix_now()),
        DENIED
    );
    ensure!(tx.execute("UPDATE work_attempts SET outcome_check=?4 WHERE owner_id=?1 AND ticket_id=?2 AND session_id=?3 AND json_extract(outcome_check,'$.state')='reserved'",
        params![store.owner_id(),t.id,c.session_id(),check.to_string()])?==1,DENIED);
    // A finish check is a narrower read than a C1 issue snapshot. Fence a
    // conflicting earlier success without rewriting the operator's baseline.
    tx.execute(
        "UPDATE work_origins SET problem='snapshot_superseded', attempted=unixepoch(),epoch=epoch+1
        WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND epoch=?4
        AND (json_extract(latest,'$.head') IS NOT ?5 OR json_extract(latest,'$.head_evidence.state') IS NOT ?6)",
        params![
            store.owner_id(),
            c.hat_id(),
            t.id,
            p.epoch,
            check["observed_head"].as_str(),
            check["state"].as_str()
        ],
    )?;
    if check["state"] == "passed" {
        a.observed_head = None;
    } else {
        let reason = if check["state"] == "wait_review" {
            "review"
        } else {
            "ci"
        };
        a.outcome = "wait".into();
        a.wait_reason = Some(reason.into());
        a.wait_source = Some(p.url);
        a.result = None;
        a.criteria = None;
        a.note = format!(
            "Completion withheld ({}). Re-read the live PR head, checks and review, repair within scope and verify again. {}",
            check["state"].as_str().unwrap_or("unknown"),
            a.note
        );
        while a.note.len() > 8000 {
            a.note.pop();
        }
    }
    Ok(Some(check))
}
