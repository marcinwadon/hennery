//! Native project tools. Scope is the live binding of a standalone session.
//! Import keys and receipts survive the session and never update an existing ticket.
use super::{Runner, config, runner_in, tools};
use crate::{
    delegation::SessionToolContext,
    store::Store,
    tickets::{CreateTicket, Criterion},
};
use anyhow::{Context, Result, ensure};
use hennery_gateway::identity::SessionIdentity;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const MAX_TICKETS: usize = 128;
const MAX_PAGE: usize = 50;

pub(crate) fn handles(name: &str) -> bool {
    matches!(
        name,
        "work_import" | "work_list_tickets" | "work_list_attempts" | "work_run_ticket"
    )
}

pub(crate) fn manifest_schema() -> Value {
    json!({"type":"array","minItems":1,"maxItems":MAX_TICKETS,"items":{
        "type":"object","additionalProperties":false,"required":["external_key","title"],"properties":{
            "external_key":{"type":"string","minLength":1,"maxLength":160},
            "title":{"type":"string","maxLength":500},"description":{"type":"string","maxLength":32768},
            "status":{"enum":["paused"]},"manual_gate":{"type":"boolean"},
            "criteria":{"type":"array","maxItems":128,"items":{"type":"object","additionalProperties":false,
                "required":["text"],"properties":{"text":{"type":"string","maxLength":2048}}}},
            "dependencies":{"type":"array","maxItems":128,"items":{"oneOf":[
                {"type":"object","additionalProperties":false,"required":["key"],"properties":{"key":{"type":"string","maxLength":160}}},
                {"type":"object","additionalProperties":false,"required":["id"],"properties":{"id":{"type":"string","maxLength":128}}}
            ]}}
        }
    }})
}

pub(crate) fn discovery() -> Vec<Value> {
    let scope = || {
        json!({"project":{"type":"string","maxLength":1024},
        "expected_runner_revision":{"type":"integer","minimum":1}})
    };
    let mut import = scope();
    import["request_key"] = json!({"type":"string","minLength":1,"maxLength":160});
    import["tickets"] = manifest_schema();
    let mut tickets = scope();
    tickets["after"] = json!({"type":"string","maxLength":128});
    tickets["limit"] = json!({"type":"integer","minimum":1,"maximum":MAX_PAGE});
    tickets["external_key"] = json!({"type":"string","minLength":1,"maxLength":160,
        "description":"Exact import key. Returns at most one matching ticket with full criteria; omit after."});
    let mut attempts = scope();
    attempts["ticket_id"] = json!({"type":"string","maxLength":128});
    attempts["before"] = json!({"type":"integer","minimum":1});
    attempts["limit"] = tickets["limit"].clone();
    let mut run = scope();
    run["ticket_id"] = attempts["ticket_id"].clone();
    run["expected_version"] = json!({"type":"integer","minimum":1});
    run["request_key"] = import["request_key"].clone();
    vec![
        tools::tool(
            "work_import",
            "Atomically import paused tickets in the current project. Use work_config_read for the revision. Supply distinct stable external keys, a stable batch request_key, and an operator request in this turn. Set manual_gate for an operator-only GO decision. Existing identical keys resolve to their original IDs. Conflicting definitions are rejected.",
            import,
            &["project", "expected_runner_revision", "request_key", "tickets"],
        ),
        tools::tool(
            "work_list_tickets",
            "List compact tickets, their dependency IDs, attempt counts and import keys for the current project. Pass next_cursor as after for the next page. Use external_key for an exact lookup with full criteria.",
            tickets,
            &["project", "expected_runner_revision"],
        ),
        tools::tool(
            "work_list_attempts",
            "List attempts for one ticket in the current project. Pass next_cursor as before for the next page.",
            attempts,
            &["project", "expected_runner_revision", "ticket_id"],
        ),
        tools::tool(
            "work_run_ticket",
            "Request one manual attempt for a paused or queued ticket in the current project as explicitly requested by the operator in this turn. Requires the current runner revision and ticket version. Works when automatic start is off and leaves that setting in place. Retry a request with the same request_key. Use work_list_attempts to check whether the attempt has started.",
            run,
            &[
                "project",
                "expected_runner_revision",
                "ticket_id",
                "expected_version",
                "request_key",
            ],
        ),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    project: String,
    expected_runner_revision: i64,
    request_key: String,
    tickets: Vec<ManifestTicket>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum InitialStatus {
    #[default]
    Paused,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestTicket {
    pub(super) external_key: String,
    pub(super) title: String,
    #[serde(default)]
    pub(super) description: String,
    #[serde(default)]
    pub(super) criteria: Vec<ManifestCriterion>,
    #[serde(default)]
    pub(super) status: InitialStatus,
    #[serde(default)]
    pub(super) manual_gate: bool,
    #[serde(default)]
    pub(super) dependencies: Vec<Reference>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestCriterion {
    pub(super) text: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reference {
    Key(String),
    Id(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketPage {
    project: String,
    expected_runner_revision: i64,
    external_key: Option<String>,
    after: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttemptPage {
    project: String,
    expected_runner_revision: i64,
    ticket_id: String,
    before: Option<i64>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunTicket {
    project: String,
    expected_runner_revision: i64,
    ticket_id: String,
    expected_version: i64,
    request_key: String,
}

pub(super) fn bounded(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.contains('\0')
}

pub(super) fn bound_project(
    tx: &Transaction<'_>,
    store: &Store,
    c: &SessionToolContext,
    project: &str,
    revision: i64,
) -> Result<Runner> {
    ensure!(bounded(project, 1024) && revision > 0, "invalid_arguments");
    let runner = runner_in(tx, store.owner_id(), c.hat_id(), project)?
        .filter(|r| r.host_id == c.host_id() && r.agent == c.agent() && r.cwd == c.canonical_cwd())
        .context("not_found")?;
    ensure!(runner.revision == revision, "work_runner_revision");
    Ok(runner)
}

pub(crate) fn execute(store: &Store, identity: &SessionIdentity, name: &str, args: Value) -> Result<Value> {
    let write = matches!(name, "work_import" | "work_run_ticket");
    let mut conn = store.conn();
    let tx = if write {
        conn.transaction_with_behavior(TransactionBehavior::Immediate)?
    } else {
        conn.transaction()?
    };
    let c = config::access(&tx, store, identity, write)?;
    let result = match name {
        "work_import" => {
            ensure!(args.to_string().len() <= 512 * 1024, "work_import_manifest");
            let input: Import = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("work_import_manifest"))?;
            bound_project(&tx, store, &c, &input.project, input.expected_runner_revision)?;
            let (_, original) = tools::operator_turn(&tx, store, &c)?.context("operator_required")?;
            import(
                &tx,
                store,
                Intake {
                    hat: c.hat_id(),
                    project: &input.project,
                    actor: &format!("session:{}:import", c.session_id()),
                    original,
                    tickets: input.tickets,
                    session_key: Some(input.request_key),
                },
            )?
        }
        "work_list_tickets" => {
            let input: TicketPage = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
            bound_project(&tx, store, &c, &input.project, input.expected_runner_revision)?;
            list_tickets(&tx, store.owner_id(), c.hat_id(), input)?
        }
        "work_list_attempts" => {
            let input: AttemptPage = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
            bound_project(&tx, store, &c, &input.project, input.expected_runner_revision)?;
            list_attempts(&tx, store.owner_id(), c.hat_id(), input)?
        }
        "work_run_ticket" => {
            let input: RunTicket = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
            bound_project(&tx, store, &c, &input.project, input.expected_runner_revision)?;
            tools::operator_turn(&tx, store, &c)?.context("operator_required")?;
            let actor = format!("session:{}:manual-run", c.session_id());
            let ticket = super::manual_run::request_in(
                &tx,
                store,
                c.hat_id(),
                Some(&input.project),
                &input.ticket_id,
                input.expected_version,
                input.expected_runner_revision,
                &input.request_key,
                &actor,
            )?;
            json!({"project":input.project,"ticket_id":ticket.id,"version":ticket.version,"status":ticket.status})
        }
        _ => anyhow::bail!("invalid_arguments"),
    };
    tx.commit()?;
    Ok(result)
}

pub(super) fn digest(value: &impl Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(value)?)))
}

struct Project<'a> {
    tx: &'a Transaction<'a>,
    owner: &'a str,
    hat: &'a str,
    key: &'a str,
}

impl Project<'_> {
    fn contains(&self, id: &str) -> Result<bool> {
        Ok(self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND id=?4)",
            params![self.owner, self.hat, self.key, id],
            |r| r.get(0),
        )?)
    }

    fn import_key(&self, key: &str) -> Result<Option<(String, String)>> {
        Ok(self.tx.query_row("SELECT ticket_id,digest FROM work_import_keys WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND external_key=?4",
            params![self.owner, self.hat, self.key, key], |r| Ok((r.get(0)?,r.get(1)?))).optional()?)
    }

    fn dependency(&self, reference: &Reference, fresh: &BTreeSet<String>) -> Result<Reference> {
        let id = match reference {
            Reference::Key(key) if fresh.contains(key) => return Ok(reference.clone()),
            Reference::Key(key) => self.import_key(key)?.context("work_import_dependency")?.0,
            Reference::Id(id) => id.clone(),
        };
        ensure!(self.contains(&id)?, "work_import_dependency");
        Ok(Reference::Id(id))
    }
}

pub(super) fn normalize(tickets: Vec<ManifestTicket>) -> Result<BTreeMap<String, ManifestTicket>> {
    ensure!((1..=MAX_TICKETS).contains(&tickets.len()), "work_import_manifest");
    let mut manifest = BTreeMap::new();
    for mut item in tickets {
        ensure!(
            bounded(&item.external_key, 160)
                && bounded(&item.title, 500)
                && item.description.len() <= 32768
                && item.criteria.len() <= 128
                && item.criteria.iter().all(|criterion| bounded(&criterion.text, 2048))
                && item.dependencies.len() <= 128
                && item.dependencies.iter().all(|r| match r {
                    Reference::Key(key) => bounded(key, 160),
                    Reference::Id(id) => bounded(id, 128),
                }),
            "work_import_manifest"
        );
        item.dependencies.sort();
        ensure!(
            manifest.insert(item.external_key.clone(), item).is_none(),
            "work_import_duplicate"
        );
    }
    Ok(manifest)
}

// Authentication, operator turn validation and external command receipts
// remain at the respective boundaries. Both paths share the same graph.
pub(crate) struct Intake<'a> {
    pub hat: &'a str,
    pub project: &'a str,
    pub actor: &'a str,
    pub original: String,
    pub tickets: Vec<ManifestTicket>,
    pub session_key: Option<String>,
}

pub(crate) fn import(tx: &Transaction<'_>, store: &Store, intake: Intake<'_>) -> Result<Value> {
    import_plan(tx, store, intake, &BTreeMap::new())
}

pub(super) fn import_plan(
    tx: &Transaction<'_>,
    store: &Store,
    intake: Intake<'_>,
    metadata: &BTreeMap<String, super::plans::Metadata>,
) -> Result<Value> {
    let Intake {
        hat,
        project,
        actor,
        original,
        tickets,
        session_key: request_key,
    } = intake;
    let owner = store.owner_id();
    ensure!(
        request_key.as_ref().is_none_or(|key| bounded(key, 160)) && (1..=MAX_TICKETS).contains(&tickets.len()),
        "work_import_manifest"
    );
    let project = Project {
        tx,
        owner,
        hat,
        key: project,
    };
    let manifest = normalize(tickets)?;
    let batch_digest = digest(&manifest)?;
    let prior: Option<String> = tx
        .query_row(
            "SELECT digest FROM work_import_receipts WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND request_key=?4",
            params![owner, project.hat, project.key, request_key],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(
        prior.as_ref().is_none_or(|d| d == &batch_digest),
        "work_import_conflict"
    );
    let mut ids = BTreeMap::new();
    let mut new_items = BTreeMap::new();
    for (key, item) in manifest {
        let hash = digest(&item)?;
        if let Some((id, existing_hash)) = project.import_key(&key)? {
            ensure!(hash == existing_hash && project.contains(&id)?, "work_import_conflict");
            ids.insert(key, id);
        } else {
            new_items.insert(key, (item, hash));
        }
    }
    let fresh: BTreeSet<_> = new_items.keys().cloned().collect();
    let mut graph = BTreeMap::new();
    for (key, (item, _)) in &new_items {
        let mut edges = BTreeSet::new();
        for reference in &item.dependencies {
            ensure!(
                edges.insert(project.dependency(reference, &fresh)?),
                "work_import_duplicate"
            );
        }
        graph.insert(key.clone(), edges);
    }
    // Topologically order the complete proposed graph before creating any rows.
    let mut order = Vec::new();
    let mut resolved = BTreeSet::new();
    while order.len() < graph.len() {
        let ready: Vec<_> = graph
            .iter()
            .filter(|(key, edges)| {
                !resolved.contains(*key)
                    && edges.iter().all(|edge| match edge {
                        Reference::Id(_) => true,
                        Reference::Key(key) => resolved.contains(key),
                    })
            })
            .map(|(key, _)| key.clone())
            .collect();
        ensure!(!ready.is_empty(), "ticket_dependency_cycle");
        resolved.extend(ready.iter().cloned());
        order.extend(ready);
    }
    let created = order.len();
    for key in order {
        let (item, hash) = new_items.remove(&key).context("work_import_manifest")?;
        let deps = graph.remove(&key).context("work_import_manifest")?;
        let dependencies = deps
            .into_iter()
            .map(|edge| match edge {
                Reference::Id(id) => Ok(id),
                Reference::Key(key) => ids.get(&key).cloned().context("work_import_dependency"),
            })
            .collect::<Result<Vec<_>>>()?;
        let mut create: CreateTicket = serde_json::from_value(json!({
            "request_key": uuid::Uuid::now_v7().to_string(), "project":project.key,
            "title": item.title, "description": item.description, "original_request":original,
            "criteria":item.criteria.into_iter().map(|criterion| Criterion { text: criterion.text, evidence: None }).collect::<Vec<_>>(),
            "dependencies":dependencies,
        }))?;
        if let Some(extra) = metadata.get(&key) {
            create.milestone.clone_from(&extra.milestone);
            create.plan_resources.clone_from(&extra.resources);
        }
        let ticket = store.create_paused_ticket_in(tx, project.hat, actor, &create, item.manual_gate)?;
        tx.execute("INSERT INTO work_import_keys(owner_id,hat_id,project,external_key,ticket_id,digest) VALUES(?1,?2,?3,?4,?5,?6)",
            params![owner, project.hat, project.key, key, ticket.id, hash])?;
        ids.insert(key, ticket.id);
    }
    if prior.is_none() && request_key.is_some() {
        tx.execute(
            "INSERT INTO work_import_receipts(owner_id,hat_id,project,request_key,digest) VALUES(?1,?2,?3,?4,?5)",
            params![owner, project.hat, project.key, request_key, batch_digest],
        )?;
    }
    Ok(json!({"project":project.key,"ticket_ids":ids,"created":created}))
}

fn page_limit(limit: Option<usize>) -> Result<usize> {
    let limit = limit.unwrap_or(25);
    ensure!((1..=MAX_PAGE).contains(&limit), "invalid_arguments");
    Ok(limit)
}

fn list_tickets(tx: &Transaction<'_>, owner: &str, hat: &str, input: TicketPage) -> Result<Value> {
    let TicketPage {
        project,
        expected_runner_revision: _,
        external_key,
        after,
        limit,
    } = input;
    ensure!(after.as_ref().is_none_or(|id| bounded(id, 128)), "invalid_arguments");
    ensure!(
        external_key
            .as_ref()
            .is_none_or(|key| bounded(key, 160) && after.is_none()),
        "invalid_arguments"
    );
    let limit = page_limit(limit)?;
    let mut statement = tx.prepare(
        "SELECT t.id,t.status,t.version,json_extract(t.body,'$.title'),json_extract(t.body,'$.archived'),
                coalesce(json_extract(t.body,'$.manual_gate'),0),
                (SELECT json_group_array(d.dependency_id) FROM work_ticket_dependencies d
                 JOIN work_tickets dep ON dep.id=d.dependency_id AND dep.owner_id=t.owner_id
                    AND dep.hat_id=t.hat_id AND dep.project=t.project
                 WHERE d.owner_id=t.owner_id AND d.hat_id=t.hat_id AND d.ticket_id=t.id),k.external_key,
                json_array_length(t.body,'$.criteria'),
                (SELECT count(*) FROM work_attempts a WHERE a.owner_id=t.owner_id AND a.ticket_id=t.id),
                (SELECT count(*) FROM work_ticket_dependencies d JOIN work_tickets dep
                    ON dep.id=d.dependency_id AND dep.owner_id=t.owner_id AND dep.hat_id=t.hat_id
                 WHERE d.owner_id=t.owner_id AND d.hat_id=t.hat_id AND d.ticket_id=t.id AND dep.status<>'done'),
                CASE WHEN ?6 IS NOT NULL THEN coalesce(json_extract(t.body,'$.criteria'),'[]') END
         FROM work_tickets t LEFT JOIN work_import_keys k
            ON k.owner_id=t.owner_id AND k.hat_id=t.hat_id AND k.project=t.project AND k.ticket_id=t.id
         WHERE t.owner_id=?1 AND t.hat_id=?2 AND t.project=?3 AND t.id>?4
            AND (?6 IS NULL OR k.external_key=?6) ORDER BY t.id LIMIT ?5",
    )?;
    let rows = statement
        .query_map(
            params![
                owner,
                hat,
                project,
                after.unwrap_or_default(),
                limit as i64 + 1,
                external_key
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, bool>(4)?,
                    r.get::<_, bool>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, Option<String>>(11)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].0.clone());
    let tickets = rows
        .into_iter()
        .take(limit)
        .map(|(id, status, version, title, archived, gate, deps, key, criteria, attempts, blockers, detail)| {
            let dependencies: Vec<String> = serde_json::from_str(&deps)?;
            let mut item = json!({"id":id,"status":status,"version":version,"title":title,"archived":archived,
                "manual_gate":gate,"dependencies":dependencies,"external_key":key,"criterion_count":criteria,"attempt_count":attempts,"blocked_dependency_count":blockers});
            if let Some(detail) = detail {
                item["criteria"] = serde_json::from_str(&detail)?;
            }
            Ok(item)
        })
        .collect::<Result<Vec<_>>>()?;
    let total = if external_key.is_some() {
        tickets.len() as i64
    } else {
        tx.query_row(
            "SELECT count(*) FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND project=?3",
            params![owner, hat, project],
            |r| r.get(0),
        )?
    };
    Ok(json!({"project":project,"tickets":tickets,"total":total,"next_cursor":next}))
}

fn list_attempts(tx: &Transaction<'_>, owner: &str, hat: &str, input: AttemptPage) -> Result<Value> {
    let AttemptPage {
        project,
        expected_runner_revision: _,
        ticket_id,
        before,
        limit,
    } = input;
    let project = Project {
        tx,
        owner,
        hat,
        key: &project,
    };
    ensure!(
        bounded(&ticket_id, 128) && before.is_none_or(|n| n > 0),
        "invalid_arguments"
    );
    ensure!(project.contains(&ticket_id)?, "not_found");
    let limit = page_limit(limit)?;
    let rows = super::runner_session::attempts_in(tx, owner, &ticket_id, before.unwrap_or(i64::MAX), limit as i64 + 1)?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].generation);
    let attempts: Vec<_> = rows
        .into_iter()
        .take(limit)
        .map(|a| {
            json!({"generation":a.generation,"manual":a.manual,"session_id":a.session_id,"phase":a.phase,
            "started_at":a.started_at,"next_check":a.next_check,"launch":a.launch})
        })
        .collect();
    let total: i64 = tx.query_row(
        "SELECT count(*) FROM work_attempts WHERE owner_id=?1 AND ticket_id=?2",
        params![owner, ticket_id],
        |r| r.get(0),
    )?;
    Ok(json!({"project":project.key,"ticket_id":ticket_id,"attempts":attempts,"total":total,"next_cursor":next}))
}
