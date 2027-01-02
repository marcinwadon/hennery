use crate::{
    delegation::SessionToolContext,
    store::Store,
    tickets::{CreateTicket, Criterion, Step, Ticket, UpdateTicket},
};
use anyhow::{Context, Result, ensure};
use hennery_gateway::identity::SessionIdentity;
use hennery_kernel::secret::unix_now;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn access(
    tx: &Transaction<'_>,
    store: &Store,
    identity: &SessionIdentity,
    write: bool,
) -> Result<(SessionToolContext, String)> {
    let c = store.file_tool_context_in(tx, identity, write)?.context("not_found")?;
    let project=tx.query_row("SELECT g.project FROM work_session_grants g JOIN work_runners r ON r.owner_id=g.owner_id AND r.hat_id=g.hat_id AND r.project=g.project
        WHERE g.owner_id=?1 AND g.hat_id=?2 AND g.session_id=?3 AND r.host_id=?4 AND r.agent=?5 AND r.cwd=?6
        AND ((r.enabled=1 AND NOT EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=g.owner_id AND a.session_id=g.session_id))
            OR EXISTS(SELECT 1 FROM work_attempt_runner_access a WHERE a.owner_id=g.owner_id AND a.session_id=g.session_id AND a.hat_id=g.hat_id AND a.project=g.project))",
        params![store.owner_id(),c.hat_id(),c.session_id(),c.host_id(),c.agent(),c.canonical_cwd()],|r|r.get(0)).optional()?.context("not_found")?;
    ensure!(
        crate::delegation_runtime::same_hat_in(tx, store.owner_id(), c.host_id(), c.hat_id(), c.canonical_cwd())?,
        "not_found"
    );
    Ok((c, project))
}
pub(crate) fn context(store: &Store, identity: &SessionIdentity, write: bool) -> Result<SessionToolContext> {
    let mut conn = store.conn();
    let tx = conn.transaction()?;
    Ok(access(&tx, store, identity, write)?.0)
}

/// Activate the accepted runner for its proposing chat, whose MCP client has
/// already discovered capture. A fresh request still checks the live runner.
pub(super) fn grant_proposer_capture_in(
    tx: &Transaction<'_>,
    owner: &str,
    hat: &str,
    session: &str,
    project: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO work_session_grants(owner_id,hat_id,project,session_id)
         SELECT ?1,r.hat_id,r.project,s.id FROM work_runners r
         JOIN sessions s ON s.owner_id=r.owner_id AND s.hat_id=r.hat_id
             AND s.host_id=r.host_id AND s.agent=r.agent AND s.cwd=r.cwd
         JOIN work_config_session_grants g ON g.owner_id=s.owner_id AND g.session_id=s.id
         WHERE r.owner_id=?1 AND r.hat_id=?2 AND s.id=?3 AND r.project=?4 AND r.enabled=1
           AND s.delegated_child=0 AND s.lifecycle='active' AND s.close_requested=0 AND s.presumed_parked=0
           AND NOT EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=s.owner_id AND a.session_id=s.id)
         ON CONFLICT(session_id) DO UPDATE SET hat_id=excluded.hat_id,project=excluded.project
         WHERE work_session_grants.owner_id=excluded.owner_id",
        params![owner, hat, session, project],
    )?;
    Ok(())
}

pub(super) fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})
}
pub(crate) fn discovery(runner_access: bool) -> Vec<Value> {
    let key = json!({"type":"string","minLength":1,"maxLength":160});
    let string = json!({"type":"string"});
    let ver = json!({"type":"integer","minimum":1});
    let criterion = json!({"type":"object","properties":{"text":string,"evidence":{"type":["string","null"]}},"required":["text"],"additionalProperties":false});
    let criteria = json!({"type":"array","items":criterion});
    let steps = json!({"type":"array","items":{"type":"object","properties":{"text":string,"done":{"type":"boolean"}},"required":["text"],"additionalProperties":false}});
    let capture = tool(
        "work_capture",
        "Omit project for normal capture with a matching enabled runner. To capture a paused ticket in a matching disabled project, supply project and expected_runner_revision from work_config_read. Capture an operator's new ticket from a normal project session, or add a child of your own active assignment. A broader proposal waits for the operator. When the operator includes a ticket URL, pass source_url for source identity, criteria and authority. The saved original request comes from their actual turn. Supply a stable request_key.",
        json!({"project":string,"expected_runner_revision":ver,"request_key":key,"title":string,"description":string,"criteria":criteria,"steps":steps,"proposal":{"type":"boolean"},"source_url":string,"related_urls":{"type":"array","maxItems":16,"items":string}}),
        &["request_key", "title"],
    );
    if !runner_access {
        return vec![capture];
    }
    vec![
        tool(
            "work_current",
            "Read your active ticket, criteria, original request, authority, linked sources and prior checkpoints. Re-read after a version conflict.",
            json!({}),
            &[],
        ),
        capture,
        tool(
            "work_link_source",
            "Register an existing external object as belonging to this assignment; this does not change remote authority. If the response names an external_steward, the object belongs to another active ticket and this assignment is suspended: stop without further changes.",
            json!({"url":string,"request_key":key,"expected_version":ver}),
            &["url", "request_key", "expected_version"],
        ),
        tool(
            "work_report",
            "Report on your current assignment. Use checkpoint for enrichment, progress or checklists; effect_started before a nonrepeatable operation, effect_resolved only after verifying its outcome. wait needs a time and condition; ask a concrete question. done requires result and current evidence for every criterion.",
            json!({"request_key":key,"expected_version":ver,"outcome":{"enum":["checkpoint","effect_started","effect_resolved","wait","ask","done"]},"note":string,"title":string,"description":string,"criteria":criteria,"steps":steps,"wait_source":{"type":"string","description":"Optional linked source URL that may wake this wait early, or timer for a timer-only wait."},"next_check":{"type":"integer","description":"Unix seconds"},"result":string}),
            &["request_key", "expected_version", "outcome", "note"],
        ),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    project: Option<String>,
    expected_runner_revision: Option<i64>,
    source_url: Option<String>,
    #[serde(default)]
    related_urls: Vec<String>,
    request_key: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    criteria: Vec<Criterion>,
    #[serde(default)]
    steps: Vec<Step>,
    #[serde(default)]
    proposal: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    request_key: String,
    expected_version: i64,
    outcome: String,
    title: Option<String>,
    note: String,
    description: Option<String>,
    criteria: Option<Vec<Criterion>>,
    steps: Option<Vec<Step>>,
    next_check: Option<i64>,
    wait_source: Option<String>,
    result: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    expected_version: i64,
    url: String,
    request_key: String,
}

fn bound(tx: &Transaction<'_>, store: &Store, c: &SessionToolContext) -> Result<Ticket> {
    assigned(tx, store, c).map(|(ticket, _)| ticket)
}

fn assigned(tx: &Transaction<'_>, store: &Store, c: &SessionToolContext) -> Result<(Ticket, i64)> {
    let (id, generation): (String, i64) = tx
        .query_row(
            "SELECT ticket_id,generation FROM work_current_assignments WHERE owner_id=?1 AND session_id=?2 AND hat_id=?3",
            params![store.owner_id(), c.session_id(), c.hat_id()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("work_assignment_changed")?;
    Ok((store.get_ticket_in(tx, c.hat_id(), &id)?, generation))
}

fn capture(tx: &Transaction<'_>, store: &Store, c: &SessionToolContext, project: &str, a: Capture) -> Result<Value> {
    let mut input: CreateTicket = serde_json::from_value(
        json!({"request_key":a.request_key,"project":project,"title":a.title,"description":a.description,"criteria":a.criteria,"steps":a.steps} ),
    )?;
    ensure!(a.source_url.is_none() && a.related_urls.is_empty(), "invalid_arguments");
    let worker: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND session_id=?2)",
        params![store.owner_id(), c.session_id()],
        |r| r.get(0),
    )?;
    if a.proposal {
        let proposals:i64=tx.query_row("SELECT count(*) FROM work_agent_receipts WHERE owner_id=?2 AND session_id=?1 AND json_extract(request,'$[0]')='work_capture' AND json_extract(request,'$[1].proposal')=1",params![c.session_id(),store.owner_id()],|r|r.get(0))?;
        ensure!(proposals < 128, "work_proposal_limit");
    }
    if worker {
        let t = bound(tx, store, c)?;
        let children:i64=tx.query_row("WITH RECURSIVE tree(id,parent_id) AS (SELECT id,parent_id FROM work_tickets WHERE owner_id=?2 AND id=?1 UNION ALL SELECT t.id,t.parent_id FROM work_tickets t JOIN tree p ON p.parent_id=t.id WHERE t.owner_id=?2),
            family(id,owner_id) AS (SELECT id,?2 FROM tree WHERE parent_id IS NULL UNION ALL SELECT t.id,?2 FROM work_tickets t JOIN family f ON t.parent_id=f.id AND f.owner_id=t.owner_id WHERE t.owner_id=?2) SELECT count(*) FROM family WHERE owner_id=?2",params![t.id,store.owner_id()],|r|r.get(0))?;
        ensure!(children < 128, "work_proposal_limit");
        if !a.proposal {
            input.parent_id = Some(t.id);
            input.authority = t.authority;
            input.require_operator_access = t.require_operator_access;
        }
    } else {
        // Only a genuine operator turn can commission standalone work.
        let origin = operator_turn(tx, store, c)?;
        ensure!(origin.is_some() || a.proposal, "operator_required");
        if let Some((_turn, original)) = origin {
            input.original_request = Some(original);
        }
    }
    let actor = format!("session:{}", c.session_id());
    if a.project.is_some() {
        return Ok(serde_json::to_value(store.create_paused_ticket_in(
            tx,
            c.hat_id(),
            &actor,
            &input,
            false,
        )?)?);
    }
    let mut t = store.create_ticket_in(tx, c.hat_id(), &actor, &input)?;
    if a.proposal {
        t = store.update_ticket_in(
            tx,
            c.hat_id(),
            &t.id,
            &actor,
            &UpdateTicket {
                expected_version: t.version,
                request_key: uuid::Uuid::now_v7().to_string(),
                status: Some("blocked".into()),
                next_action: Some("Approve the proposed scope before execution".into()),
                ..Default::default()
            },
        )?;
    }
    Ok(serde_json::to_value(t)?)
}

fn report(tx: &Transaction<'_>, store: &Store, c: &SessionToolContext, t: Ticket, mut a: Report) -> Result<Value> {
    ensure!(t.version == a.expected_version, "ticket_conflict");
    ensure!(!a.note.trim().is_empty() && a.note.len() <= 8000, "invalid_arguments");
    // A routine progress report may echo a proposed rewrite of the scope.
    // Keep the accepted scope and save progress independently.
    let mut preserved = Vec::new();
    if a.outcome == "checkpoint" {
        if a.title.is_some() && !t.provisional_title {
            a.title = None;
            preserved.push("title");
        }
        if !t.description.is_empty() && a.description.as_ref().is_some_and(|d| d != &t.description) {
            a.description = None;
            preserved.push("description");
        }
        if !t.criteria.is_empty()
            && a.criteria
                .as_ref()
                .is_some_and(|cs| cs.iter().map(|c| &c.text).ne(t.criteria.iter().map(|c| &c.text)))
        {
            a.criteria = None;
            preserved.push("criteria");
        }
    }
    if a.title.is_some() {
        ensure!(t.provisional_title && a.outcome == "checkpoint", "operator_required");
    }
    let pending: bool = tx.query_row(
        "SELECT effect_pending FROM work_attempts WHERE owner_id=?1 AND session_id=?2",
        params![store.owner_id(), c.session_id()],
        |r| r.get(0),
    )?;
    if pending {
        ensure!(
            matches!(a.outcome.as_str(), "checkpoint" | "effect_resolved" | "ask"),
            "work_effect_unresolved"
        );
    }
    if a.outcome == "effect_started" {
        let links = crate::work_rules::ticket_links_in(tx, store, c.hat_id(), &t.id)?;
        ensure!(
            !links["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|source| source["observation_uncertain"] == true
                    || source["issue"].as_str().is_some_and(|s| !s.trim().is_empty())),
            "work_source_uncertain"
        );
        ensure!(
            !links["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|source| source["handoff_required"] == true
                    || source["external_owner"].as_str().is_some_and(|s| !s.is_empty())),
            "operator_required"
        );
    }
    let status = match a.outcome.as_str() {
        "checkpoint" | "effect_started" | "effect_resolved" => "working",
        "wait" => {
            ensure!(a.next_check.is_some_and(|n| n > unix_now()), "invalid_arguments");
            "waiting"
        }
        "ask" => "blocked",
        "done" => "done",
        _ => anyhow::bail!("invalid_arguments"),
    };
    ensure!(a.outcome == "wait" || a.next_check.is_none(), "invalid_arguments");
    ensure!(a.outcome != "effect_resolved" || pending, "work_effect_unresolved");
    // Enrich an unscoped request once. Once the operator has criteria, the
    // worker supplies evidence against the same texts and may not weaken them.
    if !t.criteria.is_empty()
        && let Some(criteria) = &a.criteria
    {
        ensure!(
            criteria.iter().map(|x| &x.text).eq(t.criteria.iter().map(|x| &x.text)),
            "operator_required"
        );
    }
    ensure!(
        t.description.is_empty() || a.description.as_ref().is_none_or(|v| v == &t.description),
        "operator_required"
    );
    let wait_source = match a.wait_source.as_deref() {
        None => None,
        Some(_) if a.outcome != "wait" => anyhow::bail!("invalid_arguments"),
        Some("timer") => Some(String::new()),
        Some(raw) => {
            let url = crate::work_rules::normalized(raw)?;
            let sources = crate::work_rules::ticket_links_in(tx, store, c.hat_id(), &t.id)?;
            ensure!(
                sources["sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|s| s["url"] == url),
                "invalid_arguments"
            );
            Some(url)
        }
    };
    let update = UpdateTicket {
        request_key: a.request_key,
        expected_version: a.expected_version,
        title: a.title,
        description: a.description,
        criteria: a.criteria,
        steps: a.steps,
        status: Some(status.into()),
        next_action: Some(a.note.clone()),
        result: a.result,
        ..Default::default()
    };
    let updated = store.update_ticket_in(tx, c.hat_id(), &t.id, &format!("session:{}", c.session_id()), &update)?;
    let effect = match a.outcome.as_str() {
        "effect_started" => true,
        "effect_resolved" => false,
        _ => pending,
    };
    tx.execute("UPDATE work_attempts SET checkpoint=?3,question=?4,next_check=?5,effect_pending=?6,wait_source=?7,changed_at=unixepoch() WHERE owner_id=?1 AND session_id=?2",
      params![store.owner_id(),c.session_id(),a.note,(status=="blocked").then_some(&a.note),a.next_check,effect,wait_source])?;
    if a.outcome == "ask" && !effect {
        crate::work_decisions::record_in(tx, store, &updated, c.session_id())?;
    }
    let mut response = serde_json::to_value(updated)?;
    if !preserved.is_empty() {
        response["preserved_scope_fields"] = json!(preserved);
    }
    Ok(response)
}

pub(super) fn operator_turn(
    tx: &Transaction<'_>,
    store: &Store,
    c: &SessionToolContext,
) -> Result<Option<(String, String)>> {
    if !crate::work_decision_peers::trusted_native_turn(tx, store.owner_id(), c.session_id())? {
        return Ok(None);
    }
    let source=tx.query_row("SELECT t.turn_id,t.content FROM sessions s JOIN turns t ON t.owner_id=s.owner_id AND t.session_id=s.id AND t.turn_id=s.open_turn_id
        WHERE s.owner_id=?1 AND s.id=?2",params![store.owner_id(),c.session_id()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
    source
        .map(|(turn, raw)| {
            let text = serde_json::from_str::<Vec<Value>>(&raw)?
                .into_iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
                .join("\n");
            ensure!(!text.trim().is_empty() && text.len() <= 32768, "work_request_text");
            Ok((turn, text))
        })
        .transpose()
}

fn receipt(tx: &Transaction<'_>, store: &Store, session: &str, key: &str, request: &str) -> Result<Option<Value>> {
    let result = tx
        .query_row(
            "SELECT request,response FROM work_agent_receipts WHERE owner_id=?1 AND session_id=?2 AND request_key=?3",
            params![store.owner_id(), session, key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    result
        .map(|(prior, result)| {
            ensure!(prior == request, "operation_conflict");
            Ok(serde_json::from_str(&result)?)
        })
        .transpose()
}

pub(crate) async fn execute(
    state: &crate::AppState,
    identity: &SessionIdentity,
    name: &str,
    args: Value,
) -> Result<Value> {
    let mut result = execute_tool(state, identity, name, args).await?;
    if name == "work_capture" {
        let hat = result["hat_id"].as_str().context("missing_ticket")?;
        let ticket = result["id"].as_str().context("missing_ticket")?;
        let origin = state.operator.public_url();
        let base = origin.as_ref().map_or("http://localhost", |url| url.origin());
        let mut url = hennery_kernel::egress::Url::parse(base)?.join("/work")?;
        url.query_pairs_mut()
            .append_pair("hat", hat)
            .append_pair("ticket", ticket);
        result["ticket_url"] = json!(if origin.is_some() {
            url.to_string()
        } else {
            format!("{}?{}", url.path(), url.query().unwrap_or_default())
        });
    }
    Ok(result)
}

async fn execute_tool(state: &crate::AppState, identity: &SessionIdentity, name: &str, args: Value) -> Result<Value> {
    if name != "work_capture" || args.get("source_url").is_none_or(Value::is_null) {
        return execute_local(&state.store, identity, name, args);
    }
    let request = serde_json::to_string(&(name, &args))?;
    let a: Capture = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    ensure!(
        a.project.is_none() && a.expected_runner_revision.is_none(),
        "invalid_arguments"
    );
    let url = a.source_url.context("invalid_arguments")?;
    ensure!(
        !a.request_key.trim().is_empty()
            && a.request_key.len() <= 160
            && !a.proposal
            && a.criteria.is_empty()
            && a.steps.is_empty()
            && a.description.is_empty(),
        "invalid_arguments"
    );
    let store = &state.store;
    let (hat, project, session, turn, original) = {
        let mut conn = store.conn();
        let tx = conn.transaction()?;
        let (c, project) = access(&tx, store, identity, true)?;
        if let Some(prior) = receipt(&tx, store, c.session_id(), &a.request_key, &request)? {
            return Ok(prior);
        }
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND session_id=?2)",
                params![store.owner_id(), c.session_id()],
                |r| r.get::<_, bool>(0)
            )?,
            "operator_required"
        );
        let (turn, text) = operator_turn(&tx, store, &c)?.context("operator_required")?;
        ensure!(
            text.contains(&url) && a.related_urls.iter().all(|u| text.contains(u)),
            "work_request_url"
        );
        (c.hat_id().to_owned(), project, c.session_id().to_owned(), turn, text)
    };
    let hash = hex::encode(Sha256::digest(serde_json::to_vec(&(&session, &a.request_key))?));
    let input = crate::work_rules::Intake {
        url,
        project: project.clone(),
        request_key: format!("work-src-{hash}"),
        title: Some(a.title),
        ticket_id: None,
        rule_id: None,
        original_request: Some(original),
        related_urls: a.related_urls,
    };
    let actor = format!("session:{session}");
    let result=crate::work_rules::import(state,&hat,input,&actor,|tx,ticket|{
        let (c,current)=access(tx,store,identity,true)?;
        ensure!(current==project && c.hat_id()==hat && operator_turn(tx,store,&c)?.is_some_and(|(id,_)|id==turn),"operator_required");
        receipt(tx,store,&session,&a.request_key,&request)?;
        if let Some(ticket)=ticket{
            tx.execute("INSERT INTO work_agent_receipts(owner_id,session_id,request_key,request,response) VALUES(?1,?2,?3,?4,?5)",
                params![store.owner_id(),session,a.request_key,request,serde_json::to_string(ticket)?])?;
        }
        Ok(())
    }).await?;
    Ok(serde_json::to_value(result)?)
}

fn execute_local(store: &Store, identity: &SessionIdentity, name: &str, args: Value) -> Result<Value> {
    let mut conn = store.conn();
    let tx = conn.transaction()?;
    let capture_input = if name == "work_capture" {
        Some(serde_json::from_value::<Capture>(args.clone()).map_err(|_| anyhow::anyhow!("invalid_arguments"))?)
    } else {
        None
    };
    let (c, project) = if let Some(input) = &capture_input
        && args.get("project").is_some()
    {
        let c = super::config::access(&tx, store, identity, true)?;
        let project = input.project.as_deref().context("invalid_arguments")?;
        let revision = input.expected_runner_revision.context("invalid_arguments")?;
        ensure!(!input.proposal, "invalid_arguments");
        let runner = super::project_tools::bound_project(&tx, store, &c, project, revision)?;
        ensure!(!runner.enabled, "ticket_conflict");
        operator_turn(&tx, store, &c)?.context("operator_required")?;
        (c, project.to_owned())
    } else {
        ensure!(
            capture_input
                .as_ref()
                .is_none_or(|a| a.expected_runner_revision.is_none()),
            "invalid_arguments"
        );
        access(&tx, store, identity, true)?
    };
    if name == "work_current" {
        ensure!(args.as_object().is_some_and(|o| o.is_empty()), "invalid_arguments");
        let (t, generation) = assigned(&tx, store, &c)?;
        let manual = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_manual_runs WHERE owner_id=?1 AND hat_id=?2 AND project=?3
               AND ticket_id=?4 AND generation=?5 AND cancelled=0)",
            params![store.owner_id(), c.hat_id(), t.project, t.id, generation],
            |r| r.get(0),
        )?;
        let admission = json!({"ticket_id":t.id,"generation":generation,
            "kind":super::AdmissionKind::for_attempt(manual),"host_id":c.host_id(),"agent":c.agent(),"cwd":c.canonical_cwd()});
        let mut s=tx.prepare("SELECT generation,session_id,checkpoint,effect_pending,host_id,agent,cwd FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2 ORDER BY generation DESC LIMIT 8")?;
        let checkpoints=s.query_map(params![store.owner_id(),t.id],|r|Ok(json!({"generation":r.get::<_,i64>(0)?,"session_id":r.get::<_,Option<String>>(1)?,"checkpoint":r.get::<_,String>(2)?,"effect_pending":r.get::<_,bool>(3)?,"host_id":r.get::<_,String>(4)?,"agent":r.get::<_,String>(5)?,"cwd":r.get::<_,String>(6)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let links = crate::work_rules::ticket_links_in(&tx, store, c.hat_id(), &t.id)?;
        let repositories = crate::work_rules::project_repositories_in(&tx, store, c.hat_id(), &project)?;
        let operator_answers = {
            let mut query = tx.prepare("SELECT version,json_extract(changes,'$.next_action') FROM work_ticket_history WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND actor IN ('operator:answer','operator:resume') ORDER BY version DESC LIMIT 8")?;
            query
                .query_map(params![store.owner_id(), c.hat_id(), t.id], |r| {
                    Ok(json!({"version":r.get::<_,i64>(0)?, "answer":r.get::<_,Option<String>>(1)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let delegated_answers = {
            let mut query = tx.prepare(
                "SELECT version,json_extract(changes,'$.next_action') FROM work_ticket_history
                 WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND actor LIKE 'work-answer:%'
                 ORDER BY version DESC LIMIT 8",
            )?;
            query
                .query_map(params![store.owner_id(), c.hat_id(), t.id], |r| {
                    Ok(json!({"version":r.get::<_,i64>(0)?, "answer":r.get::<_,String>(1)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let children = {
            let mut s=tx.prepare("SELECT id,status,json_extract(body,'$.title') FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND parent_id=?3 ORDER BY id LIMIT 256")?;
            s.query_map(params![store.owner_id(), c.hat_id(), t.id], |r| {
                Ok(json!({"id":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?,"title":r.get::<_,String>(2)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let parent_scope = {
            let mut s=tx.prepare("WITH RECURSIVE ancestors(id,parent_id,body) AS (SELECT id,parent_id,body FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND id=?3
                UNION ALL SELECT p.id,p.parent_id,p.body FROM work_tickets p JOIN ancestors c ON c.parent_id=p.id WHERE p.owner_id=?1 AND p.hat_id=?2)
                SELECT id,json_extract(body,'$.original_request'),json_extract(body,'$.authority') FROM ancestors")?;
            s.query_map(params![store.owner_id(),c.hat_id(),t.parent_id],|r|Ok(json!({"id":r.get::<_,String>(0)?,"original_request":r.get::<_,String>(1)?,"authority":r.get::<_,Option<String>>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        return Ok(
            json!({"ticket":t,"admission":admission,"project_repositories":repositories,"operator_answers":operator_answers,"delegated_answers":delegated_answers,"operator_instructions":store.operator_instructions_in(&tx,c.hat_id(),&t.id)?,"parent_scope":parent_scope,"checkpoints":checkpoints,"children":children,"linked_sources":links}),
        );
    }
    let key = args
        .get("request_key")
        .and_then(Value::as_str)
        .filter(|k| !k.trim().is_empty() && k.len() <= 160)
        .context("invalid_arguments")?
        .to_owned();
    // Manual intake uses the ticket creation receipt. Worker tool receipts
    // require a runner session grant, which manual intake does not confer.
    if let Some(input) = capture_input.as_ref()
        && input.project.is_some()
    {
        let value = capture(&tx, store, &c, &project, capture_input.context("invalid_arguments")?)?;
        tx.commit()?;
        return Ok(value);
    }
    let request = serde_json::to_string(&(name, &args))?;
    if let Some(prior) = receipt(&tx, store, c.session_id(), &key, &request)? {
        return Ok(prior);
    }
    let value = match name {
        "work_capture" => capture(&tx, store, &c, &project, capture_input.context("invalid_arguments")?)?,
        "work_report" => report(
            &tx,
            store,
            &c,
            bound(&tx, store, &c)?,
            serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?,
        )?,
        "work_link_source" => {
            let input: Link = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
            ensure!(input.request_key == key, "invalid_arguments");
            let t = bound(&tx, store, &c)?;
            ensure!(input.expected_version == t.version, "ticket_conflict");
            crate::work_rules::link_ticket(&tx, store, c.hat_id(), &t.id, &input.url)?;
            // Another active steward makes this ticket observe-only: the
            // controller suspends the assignment and closes this session.
            let steward: Option<String> = tx
                .query_row(
                    "SELECT steward FROM native_work_external_stewards WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 ORDER BY steward LIMIT 1",
                    params![store.owner_id(), c.hat_id(), t.id],
                    |r| r.get(0),
                )
                .optional()?;
            json!({"linked":true,"ticket_id":t.id,"external_steward":steward,"assignment_current":steward.is_none()})
        }
        _ => anyhow::bail!("invalid_arguments"),
    };
    tx.execute(
        "INSERT INTO work_agent_receipts(session_id,request_key,request,response,owner_id) VALUES(?1,?2,?3,?4,?5)",
        params![
            c.session_id(),
            key,
            request,
            serde_json::to_string(&value)?,
            store.owner_id()
        ],
    )?;
    tx.commit()?;
    Ok(value)
}
